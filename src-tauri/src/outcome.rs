//! Structured signals read off an engine's output stream (Part 1B keep-alive).
//! Every transcript line of an observed run passes through
//! [`StreamSignals::observe_claude`], [`StreamSignals::observe_codex`] or [`StreamSignals::observe_agy`], which
//! record the CLI's own structured fields (final answer, error flags, rate
//! limits, hook blocks, permission denials, cost and usage). Later tasks classify
//! a run from these signals, never from the assistant's prose. Observers are
//! best-effort: a non-JSON line, an unknown event or a missing field is skipped.

use crate::engine::RunUsage;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

/// Claude's `rate_limit_event.rate_limit_info`, reduced to what pacing needs.
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimitInfo {
    /// `"allowed"`, `"allowed_warning"`, `"rejected"`, ...
    pub status: String,
    /// Unix seconds when the window `status` refers to resets (the top-level
    /// `resetsAt`): a rejection's wait (`WorkerOutcome::RateLimited`).
    pub resets_at: Option<u64>,
    /// The most-used window's key in `unifiedWindows`, e.g. `"seven_day"`
    /// (the top-level `rateLimitType` when that window has no `resetsAt` or
    /// there are no windows).
    pub window: Option<String>,
    /// The highest utilization (0.0..=1.0) across `unifiedWindows`.
    pub utilization: f64,
    /// When `utilization` stops applying: the most-used window's `resetsAt`,
    /// else the top-level one. Pacing (`Fleet::observe_rate_limit`) uses this,
    /// so a nearly exhausted seven-day window is not lifted at a sooner
    /// five-hour reset.
    pub usage_resets_at: Option<u64>,
}

/// What an engine's structured stream said about its run.
#[derive(Default, Clone, Debug)]
pub struct StreamSignals {
    /// claude: the `result` event's `result`; codex: the last completed `agent_message`.
    pub final_text: Option<String>,
    pub result_subtype: Option<String>,
    pub terminal_reason: Option<String>,
    pub is_error: bool,
    pub api_error_status: Option<u16>,
    /// `tool_name` of each denial in claude's `result.permission_denials`.
    pub permission_denials: Vec<String>,
    /// `"<tool_name>: <tool_input detail>"` per claude permission denial (the
    /// `command` of a Bash call, the `file_path` of an Edit/Write, else the
    /// compact input JSON; just the tool name when there is no input).
    pub denials: Vec<String>,
    /// One line per tool result the OS refused (`Operation not permitted`,
    /// `Read-only file system`): `"<first matching line> (in: <command's first line, <= 80 chars>)"`, <= 300 chars;
    /// the refusal leads so the refused path survives, and a repeated refusal line is kept once.
    pub sandbox_blocks: Vec<String>,
    /// `"<hook_event>:<hook_name>: <stderr first line>"` per claude hook that exited 2.
    pub hook_blocks: Vec<String>,
    pub rate_limit: Option<RateLimitInfo>,
    /// claude's `result.total_cost_usd`.
    pub cost_usd: Option<f64>,
    /// Tokens (and claude's reported cost) accumulated over the run.
    pub usage: RunUsage,
    /// `(name, status)` from claude's `system/init`.
    pub mcp_servers: Vec<(String, String)>,
    /// Distinct `hook_name`s of every claude hook that started or responded,
    /// blocking or not (the pre-flight lists them).
    pub hook_names: Vec<String>,
    /// Names of the plugins in claude's `system/init`.
    pub plugins: Vec<String>,
    /// codex CLI error events: `error` items, `turn.failed`, top-level `error`.
    pub error_messages: Vec<String>,
    /// codex: the last `turn.failed` message, the run's terminal failure.
    pub turn_failed: Option<String>,
    /// How many claude `system`/`api_retry` events the run saw (the CLI
    /// retrying an API call it could not complete).
    pub api_retries: u32,
    /// claude `session_id` / codex `thread_id`.
    pub session_id: Option<String>,
    /// agy: `"<action> (<display_name>)"` per entry of the `result`'s `denied_actions`.
    pub agy_denied: Vec<String>,
    /// agy: the last `AGY_ERROR:` line on stderr.
    pub agy_error: Option<AgyError>,
    /// agy: the `result`'s `finished_reason` (`stop`, `interrupted`, `print_timeout`, `error`).
    pub agy_finished: Option<String>,
    /// claude `assistant` usage per message id: a message's usage repeats on each
    /// of its content-block events, so it is counted once.
    assistant_usage: HashMap<String, (u64, u64)>,
    /// claude `tool_use` id -> the command (or path) it ran, to label a block.
    tool_commands: HashMap<String, String>,
    /// Full refusal lines already recorded in `sandbox_blocks` (which stores cut lines).
    seen_refusals: std::collections::HashSet<String>,
}

/// The JSON after `AGY_ERROR:` on `agy`'s stderr.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AgyError {
    /// `short_error`.
    pub short: String,
    /// A gRPC-style status such as `RESOURCE_EXHAUSTED` or `DEADLINE_EXCEEDED`.
    pub status: String,
    pub retryable: bool,
    pub reason: String,
}

/// The words of an `AGY_ERROR` when Gemini's content filter blocked the run (exit 3).
const AGY_CONTENT_FILTER: &str = "blocked by content safety filters";

/// "Antigravity's content filter blocked the reply: <its words>" when the run's `AGY_ERROR`
/// says Gemini's content filter blocked it (in any of its fields, any case); else `None`.
pub fn agy_content_filter(s: &StreamSignals) -> Option<String> {
    let e = s.agy_error.as_ref()?;
    let fields = [e.short.trim(), e.reason.trim(), e.status.trim()];
    let said = fields.into_iter().find(|f| f.to_lowercase().contains(AGY_CONTENT_FILTER))?;
    Some(format!("Antigravity's content filter blocked the reply: {}", said.chars().take(CRASH_TAIL_CHARS).collect::<String>()))
}

/// The most chars a stored sandbox-block line keeps.
pub(crate) const SANDBOX_LINE_CHARS: usize = 300;

/// The first line of `text` containing an OS refusal string (case-insensitive).
fn os_refusal_line(text: &str) -> Option<&str> {
    text.lines().find(|l| {
        let l = l.to_lowercase();
        l.contains("operation not permitted") || l.contains("read-only file system")
    })
}

/// The most chars of the command's first line a stored block line keeps.
const SANDBOX_CMD_CHARS: usize = 80;

/// `"<refusal line> (in: <command's first line, <= 80 chars>)"`, cut to
/// [`SANDBOX_LINE_CHARS`] chars. The refusal line leads, so it keeps the
/// refused path even when the command is a long heredoc; an over-long refusal
/// is cut from its end. A multi-line command is shown as its first line plus
/// ` …`; a first line longer than 80 chars is cut with `…`.
fn sandbox_line(command: &str, line: &str) -> String {
    let command = command.trim();
    let line = line.trim();
    let full = if command.is_empty() {
        line.to_string()
    } else {
        let first = command.lines().next().unwrap_or("").trim();
        let mut short: String = first.chars().take(SANDBOX_CMD_CHARS).collect();
        if first.chars().count() > SANDBOX_CMD_CHARS || command.lines().nth(1).is_some() {
            short.push_str(" …");
        }
        format!("{line} (in: {short})")
    };
    full.chars().take(SANDBOX_LINE_CHARS).collect()
}

impl StreamSignals {
    /// Record a sandbox block, skipping one whose refusal line this run has
    /// already recorded (a Go build refusing 20 cache files shows once).
    fn push_sandbox_block(&mut self, command: &str, line: &str) {
        if !self.seen_refusals.insert(line.trim().to_string()) {
            return;
        }
        self.sandbox_blocks.push(sandbox_line(command, line));
    }
}

fn parse(line: &str) -> Option<Value> {
    serde_json::from_str::<Value>(line.trim()).ok().filter(Value::is_object)
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `(input_tokens, output_tokens)` of a usage object; a missing count is 0.
fn token_pair(u: &Value) -> (u64, u64) {
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    (n("input_tokens"), n("output_tokens"))
}

impl StreamSignals {
    /// Record one line of `claude -p --output-format stream-json --verbose`.
    pub fn observe_claude(&mut self, line: &str) {
        let Some(v) = parse(line) else { return };
        match v.get("type").and_then(Value::as_str) {
            Some("system") => match v.get("subtype").and_then(Value::as_str) {
                Some("init") => {
                    if let Some(id) = str_of(&v, "session_id") {
                        self.session_id = Some(id);
                    }
                    if let Some(servers) = v.get("mcp_servers").and_then(Value::as_array) {
                        self.mcp_servers = servers
                            .iter()
                            .filter_map(|s| Some((str_of(s, "name")?, str_of(s, "status")?)))
                            .collect();
                    }
                    if let Some(plugins) = v.get("plugins").and_then(Value::as_array) {
                        // The same plugin name can load from two sources; key on
                        // `source` (a bare string is its own key).
                        let mut seen: Vec<String> = Vec::new();
                        self.plugins.clear();
                        for p in plugins {
                            let name = p.as_str().map(str::to_string).or_else(|| str_of(p, "name"));
                            let key = str_of(p, "source").or_else(|| name.clone());
                            let (Some(name), Some(key)) = (name, key) else { continue };
                            if !seen.contains(&key) {
                                seen.push(key);
                                self.plugins.push(name);
                            }
                        }
                    }
                }
                // The CLI retrying an API call it could not complete (no
                // connection, a dropped stream, a 5xx).
                Some("api_retry") => self.api_retries = self.api_retries.saturating_add(1),
                Some(kind @ ("hook_started" | "hook_response")) => {
                    let name = str_of(&v, "hook_name").unwrap_or_default();
                    if !name.is_empty() && !self.hook_names.contains(&name) {
                        self.hook_names.push(name.clone());
                    }
                    if kind == "hook_response" && v.get("exit_code").and_then(Value::as_i64) == Some(2) {
                        let event = str_of(&v, "hook_event").unwrap_or_default();
                        let stderr = str_of(&v, "stderr").unwrap_or_default();
                        let first = stderr.lines().next().unwrap_or("").trim().to_string();
                        self.hook_blocks.push(format!("{event}:{name}: {first}"));
                    }
                }
                _ => {}
            },
            Some("user") => {
                let blocks = v.pointer("/message/content").and_then(Value::as_array);
                for b in blocks.into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) != Some("tool_result")
                        || b.get("is_error").and_then(Value::as_bool) != Some(true)
                    {
                        continue;
                    }
                    let text = match b.get("content") {
                        Some(Value::String(t)) => t.clone(),
                        Some(Value::Array(parts)) => parts
                            .iter()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => continue,
                    };
                    if let Some(line) = os_refusal_line(&text) {
                        let cmd = str_of(b, "tool_use_id")
                            .and_then(|id| self.tool_commands.get(&id).cloned())
                            .unwrap_or_default();
                        self.push_sandbox_block(&cmd, line);
                    }
                }
            }
            Some("assistant") => {
                let Some(msg) = v.get("message") else { return };
                for b in msg.get("content").and_then(Value::as_array).into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let input = b.get("input");
                        let cmd = input
                            .and_then(|i| str_of(i, "command").or_else(|| str_of(i, "file_path")))
                            .unwrap_or_default();
                        if let Some(id) = str_of(b, "id") {
                            self.tool_commands.insert(id, cmd);
                        }
                    }
                }
                let Some(tokens) = msg.get("usage").map(token_pair) else { return };
                let id = str_of(msg, "id").unwrap_or_else(|| format!("#{}", self.assistant_usage.len()));
                self.assistant_usage.insert(id, tokens);
                // In flight: the run's tokens so far, unpriced until its result.
                self.usage.input_tokens = self.assistant_usage.values().map(|t| t.0).sum();
                self.usage.output_tokens = self.assistant_usage.values().map(|t| t.1).sum();
            }
            Some("rate_limit_event") => {
                if let Some(info) = v.get("rate_limit_info").filter(|i| i.is_object()) {
                    let resets_at = info.get("resetsAt").and_then(Value::as_u64);
                    // The most-used window (a tie goes to the later reset).
                    let top = info
                        .get("unifiedWindows")
                        .and_then(Value::as_object)
                        .into_iter()
                        .flatten()
                        .filter_map(|(k, x)| {
                            let u = x.get("utilization").and_then(Value::as_f64).filter(|u| !u.is_nan())?;
                            Some((k, u, x.get("resetsAt").and_then(Value::as_u64)))
                        })
                        .max_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)));
                    let utilization = top.map_or(0.0, |(_, u, _)| u.max(0.0));
                    let (window, usage_resets_at) = match top {
                        Some((k, _, Some(r))) => (Some(k.clone()), Some(r)),
                        _ => (str_of(info, "rateLimitType"), resets_at),
                    };
                    self.rate_limit = Some(RateLimitInfo {
                        status: str_of(info, "status").unwrap_or_default(),
                        resets_at,
                        window,
                        utilization,
                        usage_resets_at,
                    });
                }
            }
            Some("result") => {
                if let Some(text) = str_of(&v, "result") {
                    self.final_text = Some(text);
                }
                self.result_subtype = str_of(&v, "subtype").or(self.result_subtype.take());
                self.terminal_reason = str_of(&v, "terminal_reason").or(self.terminal_reason.take());
                if let Some(e) = v.get("is_error").and_then(Value::as_bool) {
                    self.is_error = e;
                }
                if let Some(s) = v.get("api_error_status").and_then(Value::as_u64) {
                    self.api_error_status = u16::try_from(s).ok();
                }
                if let Some(denials) = v.get("permission_denials").and_then(Value::as_array) {
                    for d in denials {
                        let Some(tool) = str_of(d, "tool_name") else { continue };
                        let input = d.get("tool_input");
                        let detail = input
                            .and_then(|i| str_of(i, "command").or_else(|| str_of(i, "file_path")))
                            .or_else(|| {
                                input
                                    .filter(|i| i.as_object().is_some_and(|o| !o.is_empty()))
                                    .map(Value::to_string)
                            });
                        self.denials.push(match detail {
                            Some(x) => format!("{tool}: {x}"),
                            None => tool.clone(),
                        });
                        self.permission_denials.push(tool);
                    }
                }
                if let Some(id) = str_of(&v, "session_id") {
                    self.session_id = Some(id);
                }
                // The result's usage is the run's total: it replaces the streamed
                // per-message counts rather than adding to them.
                if let Some((input, output)) = v.get("usage").map(token_pair) {
                    self.usage.input_tokens = input;
                    self.usage.output_tokens = output;
                }
                // A reported cost prices exactly this run's tokens, so the session
                // estimate stops pricing them from token rates.
                if let Some(cost) = v.get("total_cost_usd").and_then(Value::as_f64) {
                    self.cost_usd = Some(cost);
                    self.usage.cost_usd = cost;
                    self.usage.priced_input_tokens = self.usage.input_tokens;
                    self.usage.priced_output_tokens = self.usage.output_tokens;
                }
            }
            _ => {}
        }
    }

    /// Record one line of `codex exec --json`.
    /// Record one stdout line of `agy -p --output-format stream-json`: `init`
    /// gives the conversation id, `result` the reply, the error flag, the
    /// finished reason, the denied actions and the tokens (thinking tokens
    /// count as output; agy reports no cost and no cache field is kept).
    pub fn observe_agy(&mut self, line: &str) {
        let Some(v) = parse(line) else { return };
        match v.get("event").and_then(Value::as_str) {
            Some("init") => {
                if let Some(id) = str_of(&v, "conversation_id").filter(|i| !i.is_empty()) {
                    self.session_id = Some(id);
                }
            }
            Some("result") => {
                let Some(r) = v.get("result") else { return };
                self.final_text = Some(str_of(r, "response").unwrap_or_default());
                self.is_error = str_of(r, "status").as_deref() == Some("ERROR");
                self.agy_finished = str_of(r, "finished_reason");
                if let Some(m) = str_of(r, "error") {
                    self.error_messages.push(m);
                }
                self.agy_denied = r
                    .get("denied_actions")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|d| {
                                let action = str_of(d, "action")?;
                                Some(match str_of(d, "display_name").filter(|n| !n.is_empty()) {
                                    Some(n) => format!("{action} ({n})"),
                                    None => action,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(u) = r.get("usage") {
                    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    self.usage.input_tokens = n("input_tokens");
                    self.usage.output_tokens = n("output_tokens") + n("thinking_tokens");
                }
            }
            _ => {}
        }
    }

    /// Record one stderr line of an `agy` run: only `AGY_ERROR: {json}` counts.
    pub fn observe_agy_stderr(&mut self, line: &str) {
        let Some(rest) = line.trim().strip_prefix("AGY_ERROR:") else { return };
        let Some(v) = parse(rest) else { return };
        self.agy_error = Some(AgyError {
            short: str_of(&v, "short_error").unwrap_or_default(),
            status: str_of(&v, "status").unwrap_or_default(),
            retryable: v.get("retryable").and_then(Value::as_bool).unwrap_or(false),
            reason: str_of(&v, "reason").unwrap_or_default(),
        });
    }

    pub fn observe_codex(&mut self, line: &str) {
        let Some(v) = parse(line) else { return };
        match v.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                if let Some(id) = str_of(&v, "thread_id") {
                    self.session_id = Some(id);
                }
            }
            Some("item.completed") => {
                let Some(item) = v.get("item") else { return };
                match item.get("type").and_then(Value::as_str) {
                    Some("agent_message") => {
                        if let Some(text) = str_of(item, "text") {
                            self.final_text = Some(text);
                        }
                    }
                    Some("error") => {
                        if let Some(m) = str_of(item, "message") {
                            self.error_messages.push(m);
                        }
                    }
                    // Whatever the exit code: a `;` chain hides the refusal.
                    Some("command_execution") => {
                        let out = str_of(item, "aggregated_output").unwrap_or_default();
                        if let Some(line) = os_refusal_line(&out) {
                            let cmd = str_of(item, "command").unwrap_or_default();
                            self.push_sandbox_block(&cmd, line);
                        }
                    }
                    _ => {}
                }
            }
            Some("turn.failed") => {
                if let Some(m) = v.get("error").and_then(|e| str_of(e, "message")) {
                    self.turn_failed = Some(m.clone());
                    self.error_messages.push(m);
                }
            }
            Some("error") => {
                if let Some(m) = str_of(&v, "message") {
                    self.error_messages.push(m);
                }
            }
            Some("turn.completed") => {
                if let Some(u) = v.get("usage") {
                    self.usage.input_tokens += u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    self.usage.output_tokens += u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                }
            }
            _ => {}
        }
    }
}

/// How an engine process ended, before any classification of its stream.
#[derive(Clone, Debug, PartialEq)]
pub enum RunExit {
    /// Exit status 0.
    Ok,
    /// Non-zero exit; the detail is the tail of the streamed transcript.
    Failed(String),
    /// Killed by the wall-clock ceiling (`RunLimits::timeout`).
    TimedOut,
    /// Killed after `silent_secs` without output (Task 3's watchdog).
    Stalled { silent_secs: u64 },
    /// Killed through its `KillHandle` (a supervisor stop).
    Cancelled,
    /// Never started: missing binary, or the worker lockdown refused it.
    SpawnFailed(String),
    /// Killed after `secs` in which codex only reported reconnecting
    /// (`"Reconnecting... waiting for network"`): it never gives up on its own.
    Unreachable { secs: u64 },
}

/// One observed engine run: how it ended, its answer, and its stream's signals.
#[derive(Clone, Debug)]
pub struct EngineRun {
    pub exit: RunExit,
    /// `signals.final_text` when present, else the captured pipe, trimmed.
    pub output: String,
    pub signals: StreamSignals,
}

/// Time limits for one engine run.
#[derive(Clone, Copy, Debug)]
pub struct RunLimits {
    /// Wall-clock ceiling; the child is killed past it.
    pub timeout: Duration,
    /// Silence ceiling: the child is killed once no transcript line arrives for
    /// this long. `None` disables it.
    pub stall: Option<Duration>,
}

/// How one worker run ended, as recovery sees it (§8.4). [`classify`] produces
/// every variant. A worker's `NEEDS_DECISION` is not one: the orchestrator
/// reads it from a completed run's output (`RunOutcome::Question`).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerOutcome {
    Completed,
    /// Unix seconds when the limit lifts, when the engine said.
    RateLimited { resets_at: Option<u64> },
    AuthFailure { detail: String },
    ContextExhausted,
    TurnLimit,
    Timeout,
    Stalled { silent_secs: u64 },
    /// The denied tool names.
    PermissionDenied { detail: String },
    /// The blocking hooks, `"<event>:<hook>: <stderr first line>"` each.
    HookBlocked { detail: String },
    Crashed { detail: String },
    /// The network or the engine's API could not be reached (a refused
    /// connection, a DNS failure, a dropped stream, a 5xx or 529).
    Offline { detail: String },
    Cancelled,
}

/// The most of a failed run's transcript tail a `Crashed` detail keeps.
const CRASH_TAIL_CHARS: usize = 400;

/// What codex says (case-insensitive) in its error events when it cannot
/// reach the network or its API (`cli-facts-offline.md`).
const OFFLINE_KEYS: &[&str] =
    &["stream disconnected", "transport error", "network error", "waiting for network", "connection failed"];

/// `"<n> s"` under a minute, else `"<n> min"` (rounded).
fn span(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{} min", (secs + 30) / 60)
    }
}

/// The last `n` chars of `s`, trimmed.
fn tail(s: &str, n: usize) -> &str {
    let s = s.trim();
    match s.char_indices().rev().nth(n.saturating_sub(1)) {
        Some((i, _)) => s[i..].trim_start(),
        None => s,
    }
}

/// Classify one worker exit from its process status and structured stream
/// signals, never from assistant prose. The first matching row wins:
/// process-level exits (a codex run killed for only reconnecting is
/// `Offline`); then, on a failed run only (`exit != Ok` or `is_error`), rate
/// limit, auth, context and offline (claude: `terminal_reason` `api_error`
/// with no HTTP status, or a 500/502/503/504/529; codex: a terminal failure,
/// its `turn.failed` or else its last error, that is a network error); turn limit; then, again on a failed run only, hook block and
/// permission denial; then `Completed` for a clean run and `Crashed` for
/// anything else.
pub fn classify(engine: &str, exit: &RunExit, s: &StreamSignals) -> WorkerOutcome {
    use WorkerOutcome as W;
    match exit {
        RunExit::Cancelled => return W::Cancelled,
        RunExit::TimedOut => return W::Timeout,
        RunExit::Stalled { silent_secs } => return W::Stalled { silent_secs: *silent_secs },
        // The project's own hooks, plugins, MCP config or an agent taking a Mezkaa agent's
        // place: only its owner can change that, so the ticket parks like a hook block.
        RunExit::SpawnFailed(why) if engine == "agy" && crate::agy_guard::is_project_block(why) => {
            return W::HookBlocked { detail: why.trim().to_string() };
        }
        // Keep-alive's login recheck applies to a signed-out Antigravity.
        RunExit::SpawnFailed(why) if engine == "agy" && why.contains("not signed in") => {
            return W::AuthFailure { detail: why.trim().to_string() };
        }
        RunExit::SpawnFailed(why) => return W::Crashed { detail: format!("did not start: {}", why.trim()) },
        RunExit::Unreachable { secs } => return W::Offline { detail: format!("network unreachable for {}", span(*secs)) },
        RunExit::Ok | RunExit::Failed(_) => {}
    }
    let failed = *exit != RunExit::Ok || s.is_error;
    // A completed run is never reclassified from a mid-run event: the rate
    // limit, auth and context rows apply only when the run failed. (A rejected
    // rate-limit event on a completed run still feeds pacing via `rate_limit`.)
    // Codex also reports benign config warnings as `error` items on clean runs.
    let cli_errors: &[String] = if engine == "codex" && failed { &s.error_messages } else { &[] };
    let cli_error = |keys: &[&str]| {
        cli_errors.iter().find(|m| {
            let m = m.to_lowercase();
            keys.iter().any(|k| m.contains(k))
        })
    };
    let api = s.api_error_status;
    let reason = s.terminal_reason.as_deref();

    if failed {
        // Gemini's content filter: no retry, no sign-in and no rate limit fixes it.
        if let Some(detail) = agy_content_filter(s).filter(|_| engine == "agy") {
            return W::Crashed { detail };
        }
        if let Some(e) = s.agy_error.as_ref().filter(|_| engine == "agy") {
            let text = format!("{} {} {}", e.short, e.status, e.reason).to_lowercase();
            let has = |keys: &[&str]| keys.iter().any(|k| text.contains(k));
            if has(&["quota", "rate limit", "rate_limit", "ratelimit", "resource_exhausted", "429"]) {
                return W::RateLimited { resets_at: None };
            }
            if has(&["auth", "permission_denied", "401"]) {
                return W::AuthFailure { detail: e.short.trim().to_string() };
            }
            if e.retryable {
                return W::Offline { detail: e.short.trim().chars().take(CRASH_TAIL_CHARS).collect() };
            }
        }
        if s.rate_limit.as_ref().is_some_and(|r| r.status == "rejected")
            || api == Some(429)
            || cli_error(&["rate limit", "usage limit", "429"]).is_some()
        {
            return W::RateLimited { resets_at: s.rate_limit.as_ref().and_then(|r| r.resets_at) };
        }
        if let Some(code @ (401 | 403)) = api {
            let detail = match s.final_text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(text) => format!("API error {code}: {}", tail(text, CRASH_TAIL_CHARS)),
                None => format!("API error {code}"),
            };
            return W::AuthFailure { detail };
        }
        if let Some(m) = cli_error(&["unauthorized", "not logged in", "login", "401"]) {
            return W::AuthFailure { detail: m.trim().to_string() };
        }
        if matches!(reason, Some("prompt_too_long" | "context_window_exceeded"))
            || api == Some(413)
            || cli_error(&["context window", "context length"]).is_some()
        {
            return W::ContextExhausted;
        }
        // The network or the API was not reached: a numeric status above has
        // already claimed rate limits, auth and context.
        if let Some(code @ (500 | 502 | 503 | 504 | 529)) = api {
            return W::Offline { detail: format!("API error {code}") };
        }
        if reason == Some("api_error") && api.is_none() {
            let detail = match s.api_retries {
                0 => "API unreachable".to_string(),
                1 => "API unreachable after 1 retry".to_string(),
                n => format!("API unreachable after {n} retries"),
            };
            return W::Offline { detail };
        }
        // Only the run's terminal failure counts (its `turn.failed`, else its
        // last error): a reconnect blip it recovered from, or an MCP startup
        // warning, is not why it failed.
        let terminal = if cli_errors.is_empty() { None } else { s.turn_failed.as_ref().or(cli_errors.last()) };
        let offline = terminal.filter(|m| {
            let m = m.to_lowercase();
            OFFLINE_KEYS.iter().any(|k| m.contains(k))
        });
        if let Some(m) = offline {
            return W::Offline { detail: m.trim().chars().take(CRASH_TAIL_CHARS).collect() };
        }
    }
    if s.result_subtype.as_deref() == Some("error_max_turns") || reason == Some("max_turns") {
        return W::TurnLimit;
    }
    if failed && !s.hook_blocks.is_empty() {
        return W::HookBlocked { detail: s.hook_blocks.join("; ") };
    }
    if failed && !s.permission_denials.is_empty() {
        let mut tools: Vec<&str> = Vec::new();
        for t in &s.permission_denials {
            if !tools.contains(&t.as_str()) {
                tools.push(t);
            }
        }
        let detail = if s.denials.is_empty() { tools.join(", ") } else { s.denials.join("; ") };
        return W::PermissionDenied { detail };
    }
    if failed && !s.sandbox_blocks.is_empty() {
        return W::PermissionDenied { detail: format!("sandbox blocked: {}", s.sandbox_blocks.join("; ")) };
    }
    // agy ends a fully denied run as a success with no reply; only `denied_actions` says so.
    if engine == "agy" && !s.agy_denied.is_empty() && s.final_text.as_deref().is_none_or(|t| t.trim().is_empty()) {
        return W::PermissionDenied { detail: s.agy_denied.join(", ") };
    }
    if !failed {
        return W::Completed;
    }
    let transcript = match exit {
        RunExit::Failed(m) => tail(m, CRASH_TAIL_CHARS),
        _ => "",
    };
    let detail = if !transcript.is_empty() {
        transcript.to_string()
    } else if let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        r.to_string()
    } else {
        "unknown error".to_string()
    };
    W::Crashed { detail }
}

/// `HH:MM` (UTC) of a Unix time.
fn utc_hhmm(unix: u64) -> String {
    let secs = unix % 86_400;
    format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// `HH:MM` (local time) of a Unix time; UTC if the local conversion fails.
#[cfg(unix)]
pub(crate) fn local_hhmm(unix: u64) -> String {
    let Ok(t) = libc::time_t::try_from(unix) else { return utc_hhmm(unix) };
    // SAFETY: `localtime_r` writes only into `tm`, a zeroed plain-data struct we
    // own; it reads `t` by pointer and keeps neither pointer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return utc_hhmm(unix);
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

#[cfg(not(unix))]
pub(crate) fn local_hhmm(unix: u64) -> String {
    utc_hhmm(unix)
}

impl WorkerOutcome {
    /// Short human text for the timeline and story cards, e.g.
    /// `"rate-limited until 14:30"` or `"stalled (no output for 25 min)"`.
    pub fn label(&self) -> String {
        match self {
            Self::Completed => "completed".into(),
            Self::RateLimited { resets_at: Some(t) } => format!("rate-limited until {}", local_hhmm(*t)),
            Self::RateLimited { resets_at: None } => "rate-limited".into(),
            Self::AuthFailure { detail } => format!("auth failure: {detail}"),
            Self::ContextExhausted => "context window exhausted".into(),
            Self::TurnLimit => "turn limit reached".into(),
            Self::Timeout => "timed out".into(),
            Self::Stalled { silent_secs } => format!("stalled (no output for {})", span(*silent_secs)),
            Self::PermissionDenied { detail } => format!("permission denied: {detail}"),
            Self::HookBlocked { detail } => format!("blocked by hook: {detail}"),
            Self::Crashed { detail } => format!("crashed: {detail}"),
            Self::Offline { detail } => format!("offline: {detail}"),
            Self::Cancelled => "cancelled".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_plugins_and_every_hook_name_are_recorded() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"system","subtype":"init","plugins":[{"name":"superpowers","path":"/x","source":"superpowers@a"},{"name":"superpowers","path":"/y","source":"superpowers@b"},{"name":"superpowers","path":"/z","source":"superpowers@a"},"bare"]}"#);
        s.observe_claude(r#"{"type":"system","subtype":"hook_started","hook_event":"SessionStart","hook_name":"SessionStart:startup"}"#);
        s.observe_claude(r#"{"type":"system","subtype":"hook_response","hook_event":"SessionStart","hook_name":"SessionStart:startup","exit_code":0}"#);
        assert_eq!(s.plugins, vec!["superpowers", "superpowers", "bare"]);
        assert_eq!(s.hook_names, vec!["SessionStart:startup"]);
        assert!(s.hook_blocks.is_empty());
    }

    #[test]
    fn claude_signals_from_a_real_stream() {
        let mut s = StreamSignals::default();
        for l in include_str!("../tests/fixtures/claude_ok.jsonl").lines() { s.observe_claude(l); }
        assert_eq!(s.final_text.as_deref(), Some("OK"));
        assert_eq!(s.terminal_reason.as_deref(), Some("completed"));
        assert!(!s.is_error);
        assert!(s.cost_usd.unwrap() > 0.0);
        assert!(s.rate_limit.as_ref().unwrap().utilization >= 0.0);
        assert!(s.mcp_servers.iter().any(|(_, st)| st == "connected"));
    }

    #[test]
    fn codex_signals_take_the_last_agent_message_and_usage() {
        let mut s = StreamSignals::default();
        for l in include_str!("../tests/fixtures/codex_ok.jsonl").lines() { s.observe_codex(l); }
        assert_eq!(s.final_text.as_deref(), Some("OK"));
        assert!(s.usage.input_tokens > 0 && s.usage.output_tokens > 0);
    }

    #[test]
    fn hook_exit_2_is_recorded_as_a_block() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"system","subtype":"hook_response","hook_event":"PreToolUse","hook_name":"guard","exit_code":2,"outcome":"error","stderr":"no rm\nmore"}"#);
        assert_eq!(s.hook_blocks, vec!["PreToolUse:guard: no rm".to_string()]);
    }

    #[test]
    fn claude_rate_limited_stream_reports_rejection_and_429() {
        let mut s = StreamSignals::default();
        for l in include_str!("../tests/fixtures/claude_rate_limited.jsonl").lines() { s.observe_claude(l); }
        let rl = s.rate_limit.as_ref().unwrap();
        assert_eq!(rl.status, "rejected");
        assert_eq!(rl.resets_at, Some(1792691400));
        // C5: the window and pacing reset are the most-used window's (seven_day).
        assert_eq!(rl.window.as_deref(), Some("seven_day"));
        assert_eq!(rl.usage_resets_at, Some(1793149200));
        // utilization is the max over unifiedWindows (five_hour 0.09, seven_day 0.24).
        assert!((rl.utilization - 0.24).abs() < 1e-9);
        assert!(s.is_error);
        assert_eq!(s.api_error_status, Some(429));
    }

    #[test]
    fn claude_result_records_denials_cost_session_and_subtype() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"system","subtype":"init","session_id":"sid","mcp_servers":[{"name":"figma","status":"failed"}]}"#);
        s.observe_claude(r#"{"type":"system","subtype":"hook_response","hook_event":"Stop","hook_name":"ok","exit_code":0,"stderr":"x"}"#);
        s.observe_claude(r#"{"type":"result","subtype":"error_max_turns","is_error":true,"terminal_reason":"max_turns","total_cost_usd":0.5,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{}},{"tool_name":"Write"}],"result":"stopped"}"#);
        assert_eq!(s.session_id.as_deref(), Some("sid"));
        assert_eq!(s.mcp_servers, vec![("figma".to_string(), "failed".to_string())]);
        assert!(s.hook_blocks.is_empty(), "only exit code 2 is a block");
        assert_eq!(s.permission_denials, vec!["Bash".to_string(), "Write".to_string()]);
        assert_eq!(s.result_subtype.as_deref(), Some("error_max_turns"));
        assert_eq!(s.terminal_reason.as_deref(), Some("max_turns"));
        assert_eq!(s.cost_usd, Some(0.5));
        assert!((s.usage.cost_usd - 0.5).abs() < 1e-9);
        assert_eq!(s.final_text.as_deref(), Some("stopped"));
    }

    #[test]
    fn claude_tokens_count_each_message_once_and_the_result_prices_them() {
        let mut s = StreamSignals::default();
        // One message's usage repeats on each content-block event: counted once.
        s.observe_claude(r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":100,"output_tokens":20}}}"#);
        s.observe_claude(r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","name":"Read"}],"usage":{"input_tokens":100,"output_tokens":20}}}"#);
        s.observe_claude(r#"{"type":"assistant","message":{"id":"m2","content":[],"usage":{"input_tokens":150,"output_tokens":40}}}"#);
        assert_eq!((s.usage.input_tokens, s.usage.output_tokens), (250, 60));
        assert_eq!((s.usage.priced_input_tokens, s.usage.priced_output_tokens), (0, 0), "unpriced in flight");
        // The result's usage is the run total; its cost covers exactly those tokens.
        s.observe_claude(r#"{"type":"result","usage":{"input_tokens":260,"output_tokens":61},"total_cost_usd":0.25,"is_error":false,"result":"done"}"#);
        assert_eq!((s.usage.input_tokens, s.usage.output_tokens), (260, 61));
        assert_eq!((s.usage.priced_input_tokens, s.usage.priced_output_tokens), (260, 61));
        assert!((s.usage.cost_usd - 0.25).abs() < 1e-9);
    }

    #[test]
    fn claude_result_without_cost_leaves_its_tokens_unpriced() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"result","usage":{"input_tokens":10,"output_tokens":5},"is_error":false,"result":"done"}"#);
        assert_eq!((s.usage.input_tokens, s.usage.output_tokens), (10, 5));
        assert_eq!((s.usage.priced_input_tokens, s.usage.priced_output_tokens, s.usage.cost_usd), (0, 0, 0.0));
    }

    #[test]
    fn codex_error_messages_come_from_error_items_turn_failed_and_error_events() {
        let mut s = StreamSignals::default();
        for l in include_str!("../tests/fixtures/codex_ok.jsonl").lines() { s.observe_codex(l); }
        assert_eq!(s.error_messages.len(), 2, "the two config-warning error items");
        assert_eq!(s.session_id.as_deref(), Some("00000000-0000-4000-8000-000000000002"));
        s.observe_codex(r#"{"type":"turn.failed","error":{"message":"stream disconnected"}}"#);
        s.observe_codex(r#"{"type":"error","message":"usage limit reached"}"#);
        assert_eq!(&s.error_messages[2..], &["stream disconnected".to_string(), "usage limit reached".to_string()]);
    }

    #[test]
    fn codex_final_text_is_the_last_agent_message() {
        let mut s = StreamSignals::default();
        s.observe_codex(r#"{"type":"item.completed","item":{"id":"a","type":"agent_message","text":"I'll do it"}}"#);
        s.observe_codex(r#"{"type":"item.started","item":{"id":"b","type":"agent_message","text":"ignored"}}"#);
        s.observe_codex(r#"{"type":"item.completed","item":{"id":"c","type":"agent_message","text":"DONE"}}"#);
        assert_eq!(s.final_text.as_deref(), Some("DONE"));
    }

    #[test]
    fn observers_ignore_junk_and_unknown_events() {
        let mut s = StreamSignals::default();
        for l in ["", "not json", "[1,2]", r#"{"type":"mystery"}"#, r#"{"type":"result","is_error":"yes"}"#] {
            s.observe_claude(l);
            s.observe_codex(l);
        }
        assert!(s.final_text.is_none() && !s.is_error && s.error_messages.is_empty());
    }

    fn failed() -> RunExit { RunExit::Failed("exit status 1".into()) }

    fn codex_errors(msgs: &[&str]) -> StreamSignals {
        StreamSignals { error_messages: msgs.iter().map(|m| m.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn classify_maps_each_signal() {
        use WorkerOutcome as W;
        let none = StreamSignals::default();
        let rejected = StreamSignals {
            rate_limit: Some(RateLimitInfo { status: "rejected".into(), resets_at: Some(42), window: None, utilization: 1.0, usage_resets_at: Some(42) }),
            ..Default::default()
        };

        // 1. Process-level exits map directly, ahead of any stream signal.
        assert_eq!(classify("claude", &RunExit::Cancelled, &rejected), W::Cancelled);
        assert_eq!(classify("claude", &RunExit::TimedOut, &rejected), W::Timeout);
        assert_eq!(classify("codex", &RunExit::Stalled { silent_secs: 1500 }, &none), W::Stalled { silent_secs: 1500 });
        match classify("codex", &RunExit::SpawnFailed("codex not found".into()), &none) {
            W::Crashed { detail } => assert!(detail.contains("codex not found"), "{detail}"),
            other => panic!("expected Crashed, got {other:?}"),
        }

        // 2. Rate limit.
        let mut fx = StreamSignals::default();
        for l in include_str!("../tests/fixtures/claude_rate_limited.jsonl").lines() { fx.observe_claude(l); }
        assert_eq!(classify("claude", &RunExit::Ok, &fx), W::RateLimited { resets_at: Some(1792691400) });
        assert!(matches!(classify("claude", &failed(), &fx), W::RateLimited { resets_at: Some(_) }));
        assert!(fx.is_error, "the fixture's own result is an error");
        assert_eq!(classify("claude", &failed(), &rejected), W::RateLimited { resets_at: Some(42) });
        // R8: a completed run is never reclassified from a mid-run limit event.
        assert_eq!(classify("claude", &RunExit::Ok, &rejected), W::Completed);
        let errored_rejected = StreamSignals { is_error: true, ..rejected.clone() };
        assert_eq!(classify("claude", &RunExit::Ok, &errored_rejected), W::RateLimited { resets_at: Some(42) });
        let s429 = StreamSignals { api_error_status: Some(429), is_error: true, ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &s429), W::RateLimited { resets_at: None });
        for m in ["Rate limit exceeded", "You've hit your USAGE LIMIT", "unexpected status 429 Too Many Requests"] {
            assert_eq!(classify("codex", &failed(), &codex_errors(&[m])), W::RateLimited { resets_at: None }, "{m}");
        }
        // An allowed (not rejected) rate-limit event is not a limit.
        let allowed = StreamSignals {
            rate_limit: Some(RateLimitInfo { status: "allowed".into(), resets_at: Some(42), window: None, utilization: 0.5, usage_resets_at: Some(42) }),
            ..Default::default()
        };
        assert_eq!(classify("claude", &RunExit::Ok, &allowed), W::Completed);

        // 3. Auth.
        for status in [401, 403] {
            let s = StreamSignals { api_error_status: Some(status), is_error: true, ..Default::default() };
            assert!(matches!(classify("claude", &failed(), &s), W::AuthFailure { .. }), "{status}");
            let clean = StreamSignals { is_error: false, ..s };
            assert_eq!(classify("claude", &RunExit::Ok, &clean), W::Completed, "{status} on a completed run");
        }
        for m in ["401 Unauthorized", "Not logged in", "Please run codex login"] {
            match classify("codex", &failed(), &codex_errors(&[m])) {
                W::AuthFailure { detail } => assert!(detail.contains(m), "{detail}"),
                other => panic!("{m}: expected AuthFailure, got {other:?}"),
            }
        }

        // 4. Context.
        for reason in ["prompt_too_long", "context_window_exceeded"] {
            let s = StreamSignals { terminal_reason: Some(reason.into()), is_error: true, ..Default::default() };
            assert_eq!(classify("claude", &failed(), &s), W::ContextExhausted, "{reason}");
            let clean = StreamSignals { is_error: false, ..s };
            assert_eq!(classify("claude", &RunExit::Ok, &clean), W::Completed, "{reason} on a completed run");
        }
        let clean413 = StreamSignals { api_error_status: Some(413), ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &clean413), W::Completed);
        let s413 = StreamSignals { api_error_status: Some(413), is_error: true, ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &s413), W::ContextExhausted);
        for m in ["Your input exceeds the context window", "maximum Context Length exceeded"] {
            assert_eq!(classify("codex", &failed(), &codex_errors(&[m])), W::ContextExhausted, "{m}");
        }

        // 5. Turn limit.
        let max_turns = StreamSignals { result_subtype: Some("error_max_turns".into()), is_error: true, ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &max_turns), W::TurnLimit);
        let reason_turns = StreamSignals { terminal_reason: Some("max_turns".into()), ..Default::default() };
        assert_eq!(classify("claude", &failed(), &reason_turns), W::TurnLimit);

        // 6. Hook block on a failed run (a non-zero exit or is_error).
        let hooks = StreamSignals { hook_blocks: vec!["PreToolUse:guard: no rm".into(), "Stop:lint: dirty".into()], ..Default::default() };
        assert_eq!(
            classify("claude", &failed(), &hooks),
            W::HookBlocked { detail: "PreToolUse:guard: no rm; Stop:lint: dirty".into() }
        );
        let hooks_err = StreamSignals { is_error: true, ..hooks.clone() };
        assert!(matches!(classify("claude", &RunExit::Ok, &hooks_err), W::HookBlocked { .. }));

        // 7. Permission denial on a failed run; a hook block outranks it.
        let denied = StreamSignals { permission_denials: vec!["Bash".into(), "Write".into()], ..Default::default() };
        assert_eq!(classify("claude", &failed(), &denied), W::PermissionDenied { detail: "Bash, Write".into() });
        let both = StreamSignals { permission_denials: vec!["Bash".into()], ..hooks.clone() };
        assert!(matches!(classify("claude", &failed(), &both), W::HookBlocked { .. }));

        // 8. A clean exit completes, even with a hook block or a denial on the way.
        assert_eq!(classify("claude", &RunExit::Ok, &none), W::Completed);
        assert_eq!(classify("claude", &RunExit::Ok, &hooks), W::Completed);
        assert_eq!(classify("claude", &RunExit::Ok, &denied), W::Completed);
        // R5: codex's benign config-warning error items never fail a clean run.
        let mut warn = StreamSignals::default();
        for l in include_str!("../tests/fixtures/codex_ok.jsonl").lines() { warn.observe_codex(l); }
        assert!(!warn.error_messages.is_empty());
        assert_eq!(classify("codex", &RunExit::Ok, &warn), W::Completed);
        assert_eq!(classify("codex", &RunExit::Ok, &codex_errors(&["usage limit reached"])), W::Completed);
        // Codex error keywords are a codex signal: they never classify a claude run.
        assert!(matches!(classify("claude", &failed(), &codex_errors(&["usage limit reached"])), W::Crashed { .. }));

        // 9. Anything else crashed: the Failed tail, else terminal_reason, else "unknown error".
        assert_eq!(classify("claude", &failed(), &none), W::Crashed { detail: "exit status 1".into() });
        assert_eq!(
            classify("codex", &failed(), &codex_errors(&["exec failed"])),
            W::Crashed { detail: "exit status 1".into() }
        );
        let odd = StreamSignals { is_error: true, terminal_reason: Some("refusal".into()), ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &odd), W::Crashed { detail: "refusal".into() });
        assert_eq!(classify("claude", &RunExit::Failed("  \n".into()), &odd), W::Crashed { detail: "refusal".into() });
        let bare = StreamSignals { is_error: true, ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &bare), W::Crashed { detail: "unknown error".into() });
        // A long Failed transcript is cut to its tail.
        let long = format!("{}THE END", "x".repeat(5000));
        match classify("claude", &RunExit::Failed(long), &none) {
            W::Crashed { detail } => assert!(detail.len() < 1000 && detail.ends_with("THE END"), "{}", detail.len()),
            other => panic!("expected Crashed, got {other:?}"),
        }
    }

    const CLAUDE_SANDBOX_USE: &str = r#"{"type":"assistant","message":{"id":"m9","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"touch /Users/dev/.mezkaa-probe-xyz"}}]}}"#;
    const CLAUDE_SANDBOX_RESULT: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","is_error":true,"content":"Exit code 1\ntouch: /Users/dev/.mezkaa-probe-xyz: Operation not permitted"}]}}"#;
    const CODEX_SANDBOX_ITEM: &str = r#"{"type":"item.completed","item":{"id":"item_3","type":"command_execution","command":"/bin/zsh -lc 'echo hi > /Users/dev/.mezkaa-probe-cx2 ; echo done'","aggregated_output":"done\nzsh:1: operation not permitted: /Users/dev/.mezkaa-probe-cx2\n","exit_code":0,"status":"completed"}}"#;

    #[test]
    fn claude_denial_keeps_tool_input() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"result","is_error":true,"permission_denials":[{"tool_name":"Bash","tool_use_id":"toolu_01CVx6u8Tm2G5zTFkzejfwJp","tool_input":{"command":"touch x","description":"Create empty file named x in working directory"}},{"tool_name":"Write","tool_use_id":"t2","tool_input":{"file_path":"/etc/x","content":"y"}},{"tool_name":"Read"}],"result":"denied"}"#);
        assert_eq!(s.permission_denials, vec!["Bash", "Write", "Read"]);
        assert_eq!(s.denials, vec!["Bash: touch x", "Write: /etc/x", "Read"]);
        assert_eq!(
            classify("claude", &failed(), &s),
            WorkerOutcome::PermissionDenied { detail: "Bash: touch x; Write: /etc/x; Read".into() }
        );
        // Without tool_input detail, the tool names are the fallback.
        let names = StreamSignals { permission_denials: vec!["Bash".into(), "Write".into()], ..Default::default() };
        assert_eq!(classify("claude", &failed(), &names), WorkerOutcome::PermissionDenied { detail: "Bash, Write".into() });
    }

    #[test]
    fn claude_sandbox_write_block_is_recorded() {
        let mut s = StreamSignals::default();
        s.observe_claude(CLAUDE_SANDBOX_USE);
        s.observe_claude(CLAUDE_SANDBOX_RESULT);
        assert_eq!(s.sandbox_blocks.len(), 1);
        assert!(s.sandbox_blocks[0].contains("touch /Users/dev/.mezkaa-probe-xyz"), "{:?}", s.sandbox_blocks);
        assert!(s.sandbox_blocks[0].contains("Operation not permitted"), "{:?}", s.sandbox_blocks);
        assert!(s.permission_denials.is_empty());
        // A non-error result with the string is not a block.
        let mut t = StreamSignals::default();
        t.observe_claude(&CLAUDE_SANDBOX_RESULT.replace("\"is_error\":true", "\"is_error\":false"));
        assert!(t.sandbox_blocks.is_empty());
    }

    #[test]
    fn sandbox_line_leads_with_refusal_and_survives_long_commands() {
        let refusal = "open /Users/u/Library/Caches/go-build/e9/abc-d: operation not permitted";
        let cmd = format!("cat > internal/utils/slug.go <<'EOF'\n{}\nEOF\ngo build ./...", "package utils\n".repeat(100));
        let l = sandbox_line(&cmd, refusal);
        assert!(l.starts_with(refusal), "{l}");
        assert!(l.contains("(in: cat > internal/utils/slug.go <<'EOF' …)"), "{l}");
        assert!(l.chars().count() <= 300);
        let long_first = sandbox_line(&"x".repeat(500), refusal);
        assert!(long_first.starts_with(refusal) && long_first.contains('…') && long_first.chars().count() <= 300);
        let long_refusal = format!("open /Users/u/Library/Caches/go-build/{}: operation not permitted", "a".repeat(400));
        let cut = sandbox_line("go build", &long_refusal);
        assert!(cut.starts_with("open /Users/u/Library/Caches/go-build/") && cut.chars().count() == 300);
        assert_eq!(sandbox_line("", refusal), refusal);
    }

    #[test]
    fn heredoc_then_go_build_block_names_the_cache_path_and_dedups() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"cat > a.go <<'EOF'\npackage a\nEOF\ngo build ./..."}}]}}"#);
        let res = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","is_error":true,"content":"open /Users/u/Library/Caches/go-build/e9/x: operation not permitted"}]}}"#;
        s.observe_claude(res);
        s.observe_claude(res);
        assert_eq!(s.sandbox_blocks.len(), 1, "{:?}", s.sandbox_blocks);
        assert!(s.sandbox_blocks[0].starts_with("open /Users/u/Library/Caches/go-build/e9/x"), "{:?}", s.sandbox_blocks);
    }

    #[test]
    fn an_over_long_refusal_line_still_dedups() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"go build"}}]}}"#);
        let res = format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"tu1","is_error":true,"content":"open /Users/u/Library/Caches/go-build/{}: operation not permitted"}}]}}}}"#,
            "a".repeat(400)
        );
        s.observe_claude(&res);
        s.observe_claude(&res);
        assert_eq!(s.sandbox_blocks.len(), 1, "{:?}", s.sandbox_blocks);
    }

    #[test]
    fn codex_sandbox_write_block_is_recorded() {
        let mut s = StreamSignals::default();
        s.observe_codex(CODEX_SANDBOX_ITEM);
        assert_eq!(s.sandbox_blocks.len(), 1);
        assert!(s.sandbox_blocks[0].contains("echo hi >"), "{:?}", s.sandbox_blocks);
        assert!(s.sandbox_blocks[0].contains("operation not permitted: /Users/dev/.mezkaa-probe-cx2"), "{:?}", s.sandbox_blocks);
        assert!(!s.sandbox_blocks[0].contains("done\n"));
        assert!(s.sandbox_blocks[0].len() <= 300);
        // item.started and agent prose are never matched.
        let mut t = StreamSignals::default();
        t.observe_codex(r#"{"type":"item.started","item":{"id":"i","type":"command_execution","command":"x","aggregated_output":"Operation not permitted","exit_code":null,"status":"in_progress"}}"#);
        t.observe_codex(r#"{"type":"item.completed","item":{"id":"a","type":"agent_message","text":"Operation not permitted"}}"#);
        assert!(t.sandbox_blocks.is_empty());
    }

    #[test]
    fn failed_run_with_sandbox_block_is_permission_denied() {
        let mut s = StreamSignals::default();
        s.observe_codex(CODEX_SANDBOX_ITEM);
        match classify("codex", &failed(), &s) {
            WorkerOutcome::PermissionDenied { detail } => {
                assert!(detail.starts_with("sandbox blocked: "), "{detail}");
                assert!(detail.contains("operation not permitted"), "{detail}");
            }
            other => panic!("expected PermissionDenied, got {other:?}"),
        }
        assert_eq!(classify("codex", &RunExit::Ok, &s), WorkerOutcome::Completed);
        // A real denial outranks the sandbox row.
        s.permission_denials = vec!["Bash".into()];
        assert_eq!(classify("codex", &failed(), &s), WorkerOutcome::PermissionDenied { detail: "Bash".into() });
    }

    #[test]
    fn os_error_text_in_assistant_prose_is_ignored() {
        let mut s = StreamSignals::default();
        s.observe_claude(r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"I got Operation not permitted and Read-only file system errors"}]}}"#);
        s.observe_claude(r#"{"type":"result","is_error":false,"result":"Operation not permitted"}"#);
        assert!(s.sandbox_blocks.is_empty());
        assert_eq!(classify("claude", &failed(), &s), WorkerOutcome::Crashed { detail: "exit status 1".into() });
    }

    #[test]
    fn classify_tolerates_unknown_and_malformed_events() {
        let mut s = StreamSignals::default();
        for l in ["not json", "{}", r#"{"type":"brand_new_event"}"#, r#"{"type":"result"}"#] {
            s.observe_claude(l);
        }
        assert!(matches!(classify("claude", &RunExit::Failed("x".into()), &s), WorkerOutcome::Crashed { .. }));
        let errored = StreamSignals { is_error: true, ..Default::default() };
        assert_ne!(classify("claude", &RunExit::Ok, &errored), WorkerOutcome::Completed);
    }

    #[test]
    fn labels_are_human_readable() {
        let t = 1792691400;
        let rl = WorkerOutcome::RateLimited { resets_at: Some(t) }.label();
        assert!(rl.contains("rate-limited"), "{rl}");
        let hhmm = rl.rsplit(' ').next().unwrap();
        assert!(hhmm.len() == 5 && hhmm.as_bytes()[2] == b':', "{rl}");
        assert_eq!(WorkerOutcome::RateLimited { resets_at: None }.label(), "rate-limited");
        let st = WorkerOutcome::Stalled { silent_secs: 1500 }.label();
        assert!(st.contains("25 min"), "{st}");
        assert_eq!(utc_hhmm(14 * 3600 + 30 * 60 + 59), "14:30");
        assert_eq!(utc_hhmm(86_400 * 3 + 5 * 60), "00:05");
        assert!(WorkerOutcome::HookBlocked { detail: "PreToolUse:guard: no rm".into() }.label().contains("no rm"));
        assert!(WorkerOutcome::Crashed { detail: "boom".into() }.label().contains("boom"));
        for o in [
            WorkerOutcome::Completed, WorkerOutcome::ContextExhausted, WorkerOutcome::TurnLimit,
            WorkerOutcome::Timeout, WorkerOutcome::Cancelled,
            WorkerOutcome::AuthFailure { detail: "x".into() }, WorkerOutcome::PermissionDenied { detail: "Bash".into() },
        ] {
            assert!(!o.label().is_empty(), "{o:?}");
        }
    }

    // ---- offline (Task 17), verbatim from cli-facts-offline.md ----------

    const CLAUDE_RETRY_1: &str = r#"{"type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 10, "retry_delay_ms": 569, "error_status": null, "error": "unknown", "session_id": "8db05b5e-e009-4ab7-9f32-4f3f800236e4", "uuid": "b018f3d9-c04c-430d-a9b4-3590f8bdf863"}"#;
    const CLAUDE_RETRY_10: &str = r#"{"type": "system", "subtype": "api_retry", "attempt": 10, "max_retries": 10, "retry_delay_ms": 35544, "error_status": null, "error": "unknown", "session_id": "8db05b5e-e009-4ab7-9f32-4f3f800236e4", "uuid": "1c06544d-086e-44af-9862-378520c23430"}"#;
    const CLAUDE_CLOSED_PORT: &str = r#"{"duration_api_ms": 0, "stop_reason": "stop_sequence", "session_id": "8db05b5e-e009-4ab7-9f32-4f3f800236e4", "total_cost_usd": 0, "permission_denials": [], "terminal_reason": "api_error", "fast_mode_state": "off", "fast_mode_disabled_reason": "sdk_opt_in_required", "safety_stops": 0, "is_error": true, "num_turns": 1, "subtype": "success", "api_error_status": null, "result": "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)", "type": "result", "duration_ms": 180444, "uuid": "167407de-fafe-46f7-98b6-0e98fedddc1c", "queued_turn_count": 0, "result_index": 0}"#;
    const CLAUDE_SYNTHETIC: &str = r#"{"type": "assistant", "message": {"diagnostics": null, "id": "2b57a996-8e16-44c4-9903-4b02457f227c", "container": null, "model": "<synthetic>", "role": "assistant", "stop_details": null, "stop_reason": "stop_sequence", "stop_sequence": "", "type": "message", "content": [{"type": "text", "text": "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)"}], "context_management": null}, "parent_tool_use_id": null, "session_id": "8db05b5e-e009-4ab7-9f32-4f3f800236e4", "uuid": "b6237d9a-0007-4c21-bbcc-0fea71053f28", "timestamp": "2026-10-25T10:36:08.018Z", "error": "server_error", "is_api_error_message": true}"#;
    const CLAUDE_DNS: &str = r#"{"duration_api_ms": 0, "stop_reason": "stop_sequence", "session_id": "4974edb5-4ddc-4793-82c5-0c50259c1ad2", "total_cost_usd": 0, "permission_denials": [], "terminal_reason": "api_error", "fast_mode_state": "off", "fast_mode_disabled_reason": "sdk_opt_in_required", "safety_stops": 0, "is_error": true, "num_turns": 1, "subtype": "success", "api_error_status": null, "result": "API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)", "type": "result", "duration_ms": 179603, "uuid": "f3ea4565-e82b-4e60-bde1-3f3e9fc8fcbb", "queued_turn_count": 0, "result_index": 0}"#;
    const CLAUDE_MID_RESPONSE_RETRY: &str = r#"{"type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 10, "retry_delay_ms": 517, "error_status": null, "error": "unknown", "session_id": "efe3b5ac-474c-4318-b688-20e910a23233", "uuid": "98d8e2c7-e05f-4ee0-8830-84a9908ed4f6"}"#;
    const CLAUDE_MID_RESPONSE: &str = r#"{"duration_api_ms": 0, "stop_reason": "stop_sequence", "session_id": "efe3b5ac-474c-4318-b688-20e910a23233", "total_cost_usd": 4.7999999999999994e-05, "permission_denials": [], "terminal_reason": "api_error", "fast_mode_state": "off", "fast_mode_disabled_reason": "sdk_opt_in_required", "safety_stops": 0, "is_error": true, "num_turns": 1, "subtype": "success", "api_error_status": null, "result": "API Error: API returned an empty or malformed response (HTTP 200) — check for a proxy or gateway intercepting the request. Response: content-type event-stream, body is an event stream (the non-streaming request was answered with a stream), 412 bytes, request-id absent. This was the non-streaming retry of streaming request (no Anthropic request-id), which failed with: stream_truncated, StreamTruncatedError, StreamTruncated; 2 stream events received, first after 5 ms, none in the final 205 ms.", "type": "result", "duration_ms": 1401, "uuid": "00f00c4e-73ff-496a-a30f-238e12e432d0", "queued_turn_count": 0, "result_index": 0}"#;
    const CLAUDE_MID_RESPONSE_CHUNKED: &str = r#"{"duration_api_ms": 0, "stop_reason": "stop_sequence", "session_id": "08a70aa7-6d24-4a0e-9790-1c10788ef000", "total_cost_usd": 0, "permission_denials": [], "terminal_reason": "api_error", "fast_mode_state": "off", "fast_mode_disabled_reason": "sdk_opt_in_required", "safety_stops": 0, "is_error": true, "num_turns": 1, "subtype": "success", "api_error_status": null, "result": "API Error: InvalidHTTPResponse fetching \"http://127.0.0.1:18766/v1/messages?beta=true\". For more information, pass `verbose: true` in the second argument to fetch()", "type": "result", "duration_ms": 257, "uuid": "f468f932-85fc-4c96-808c-5914dd49a408", "queued_turn_count": 0, "result_index": 0}"#;
    const CLAUDE_PROXY_403: &str = r#"{"type":"result","subtype":"success","is_error":true,"terminal_reason":"api_error","api_error_status":403,"result":"Failed to authenticate. API Error: 403 Connection blocked by network allowlist"}"#;

    const CODEX_MID_RESPONSE: &[&str] = &[
        r#"{"type":"thread.started","thread_id":"01a172a5-4cdc-7dd2-8206-f4b0ead776f7"}"#,
        r#"{"type":"turn.started"}"#,
        r#"{"type":"error","message":"Reconnecting... 1/5 (stream disconnected before completion: Transport error: network error: error decoding response body)"}"#,
        r#"{"type":"error","message":"Reconnecting... 2/5 (stream disconnected before completion: Transport error: network error: error decoding response body)"}"#,
        r#"{"type":"error","message":"Reconnecting... 3/5 (stream disconnected before completion: Transport error: network error: error decoding response body)"}"#,
        r#"{"type":"error","message":"Reconnecting... 4/5 (stream disconnected before completion: Transport error: network error: error decoding response body)"}"#,
        r#"{"type":"error","message":"Reconnecting... 5/5 (stream disconnected before completion: Transport error: network error: error decoding response body)"}"#,
        r#"{"type":"error","message":"stream disconnected before completion: Transport error: network error: error decoding response body"}"#,
        r#"{"type":"turn.failed","error":{"message":"stream disconnected before completion: Transport error: network error: error decoding response body"}}"#,
    ];

    fn claude_run(lines: &[&str]) -> StreamSignals {
        let mut s = StreamSignals::default();
        for l in lines {
            s.observe_claude(l);
        }
        s
    }

    #[test]
    fn claude_network_failure_is_offline() {
        // Closed port: ten retries, then the result (exit 1).
        let s = claude_run(&[CLAUDE_RETRY_1, CLAUDE_RETRY_10, CLAUDE_SYNTHETIC, CLAUDE_CLOSED_PORT]);
        assert_eq!(s.api_retries, 2);
        assert_eq!(classify("claude", &failed(), &s), WorkerOutcome::Offline { detail: "API unreachable after 2 retries".into() });
        // DNS failure.
        let s = claude_run(&[CLAUDE_RETRY_1, CLAUDE_DNS]);
        assert_eq!(classify("claude", &failed(), &s), WorkerOutcome::Offline { detail: "API unreachable after 1 retry".into() });
        // Mid-response drops, with one retry and with none.
        let s = claude_run(&[CLAUDE_MID_RESPONSE_RETRY, CLAUDE_MID_RESPONSE]);
        assert!(matches!(classify("claude", &failed(), &s), WorkerOutcome::Offline { .. }));
        let s = claude_run(&[CLAUDE_MID_RESPONSE_CHUNKED]);
        assert_eq!(s.api_retries, 0);
        assert_eq!(classify("claude", &failed(), &s), WorkerOutcome::Offline { detail: "API unreachable".into() });
        // is_error alone fails the run: the same result on exit 0 is offline too.
        assert!(matches!(classify("claude", &RunExit::Ok, &s), WorkerOutcome::Offline { .. }));
        assert_eq!(WorkerOutcome::Offline { detail: "API unreachable".into() }.label(), "offline: API unreachable");
    }

    #[test]
    fn claude_429_and_401_are_not_offline() {
        // A numeric status wins over terminal_reason "api_error".
        let base = StreamSignals { is_error: true, terminal_reason: Some("api_error".into()), api_retries: 3, ..Default::default() };
        let s429 = StreamSignals { api_error_status: Some(429), ..base.clone() };
        assert_eq!(classify("claude", &failed(), &s429), WorkerOutcome::RateLimited { resets_at: None });
        for code in [401, 403] {
            let s = StreamSignals { api_error_status: Some(code), ..base.clone() };
            assert!(matches!(classify("claude", &failed(), &s), WorkerOutcome::AuthFailure { .. }), "{code}");
        }
        // The sandbox proxy's 403 reads as auth, never offline.
        assert!(matches!(classify("claude", &failed(), &claude_run(&[CLAUDE_PROXY_403])), WorkerOutcome::AuthFailure { .. }));
        let s413 = StreamSignals { api_error_status: Some(413), ..base.clone() };
        assert_eq!(classify("claude", &failed(), &s413), WorkerOutcome::ContextExhausted);
        // A 400 is a bad request, not an outage.
        let s400 = StreamSignals { api_error_status: Some(400), ..base };
        assert!(matches!(classify("claude", &failed(), &s400), WorkerOutcome::Crashed { .. }));
        // A completed run is never offline, whatever it saw on the way.
        let clean = StreamSignals { terminal_reason: Some("api_error".into()), api_retries: 2, ..Default::default() };
        assert_eq!(classify("claude", &RunExit::Ok, &clean), WorkerOutcome::Completed);
    }

    #[test]
    fn claude_5xx_and_529_are_offline() {
        for code in [500u16, 502, 503, 504, 529] {
            let s = StreamSignals { is_error: true, terminal_reason: Some("api_error".into()), api_error_status: Some(code), ..Default::default() };
            assert_eq!(classify("claude", &failed(), &s), WorkerOutcome::Offline { detail: format!("API error {code}") }, "{code}");
        }
        let s501 = StreamSignals { is_error: true, api_error_status: Some(501), ..Default::default() };
        assert!(matches!(classify("claude", &failed(), &s501), WorkerOutcome::Crashed { .. }));
    }

    #[test]
    fn codex_stream_disconnect_is_offline() {
        let mut s = StreamSignals::default();
        // Every codex run starts with the two config-warning error items.
        for l in include_str!("../tests/fixtures/codex_ok.jsonl").lines().filter(|l| l.contains(r#""type":"error""#)) {
            s.observe_codex(l);
        }
        assert_eq!(s.error_messages.len(), 2, "the config warnings");
        for l in CODEX_MID_RESPONSE {
            s.observe_codex(l);
        }
        assert_eq!(
            classify("codex", &failed(), &s),
            WorkerOutcome::Offline {
                detail: "stream disconnected before completion: Transport error: network error: error decoding response body".into()
            }
        );
        let waiting = codex_errors(&["Reconnecting... waiting for network (Connection failed: error sending request)"]);
        assert!(matches!(classify("codex", &failed(), &waiting), WorkerOutcome::Offline { .. }));
        // The never-give-up kill (RunExit::Unreachable) is offline whatever the stream said.
        assert_eq!(
            classify("codex", &RunExit::Unreachable { secs: 300 }, &waiting),
            WorkerOutcome::Offline { detail: "network unreachable for 5 min".into() }
        );
        // A clean codex run is never offline.
        assert_eq!(classify("codex", &RunExit::Ok, &s), WorkerOutcome::Completed);
        // A rate limit still wins.
        let both = codex_errors(&["stream disconnected", "usage limit reached"]);
        assert_eq!(classify("codex", &failed(), &both), WorkerOutcome::RateLimited { resets_at: None });
    }

    #[test]
    fn codex_is_offline_only_when_the_run_ended_on_the_network() {
        let codex = |lines: &[&str]| {
            let mut s = StreamSignals::default();
            for l in lines {
                s.observe_codex(l);
            }
            classify("codex", &failed(), &s)
        };
        // A blip reconnected, then the run failed for a real reason.
        let recovered = codex(&[
            CODEX_MID_RESPONSE[2],
            r#"{"type":"turn.failed","error":{"message":"exec error: sandbox setup failed"}}"#,
        ]);
        assert!(matches!(recovered, WorkerOutcome::Crashed { .. }), "{recovered:?}");
        // A leading MCP startup warning mentions a connection, then a real failure.
        let mcp = codex(&[
            r#"{"type":"item.completed","item":{"id":"item_0","type":"error","message":"MCP client for `figma` failed to start: transport error: connection failed"}}"#,
            r#"{"type":"error","message":"model refused the request"}"#,
        ]);
        assert!(matches!(mcp, WorkerOutcome::Crashed { .. }), "{mcp:?}");
        // turn.failed is the terminal failure, even with a later error event.
        let late = codex(&[
            r#"{"type":"turn.failed","error":{"message":"stream disconnected before completion: Transport error: network error: error decoding response body"}}"#,
            r#"{"type":"error","message":"shutting down"}"#,
        ]);
        assert!(matches!(late, WorkerOutcome::Offline { .. }), "{late:?}");
        // No turn.failed: the last error message decides.
        let waiting = codex(&[
            r#"{"type":"error","message":"model refused the request"}"#,
            r#"{"type":"error","message":"Reconnecting... waiting for network (Connection failed: error sending request)"}"#,
        ]);
        assert!(matches!(waiting, WorkerOutcome::Offline { .. }), "{waiting:?}");
    }

    #[test]
    fn codex_missing_env_var_is_not_offline() {
        let mut s = StreamSignals::default();
        s.observe_codex(r#"{"type":"error","message":"Missing environment variable: `OFFL_KEY`."}"#);
        s.observe_codex(r#"{"type":"turn.failed","error":{"message":"Missing environment variable: `OFFL_KEY`."}}"#);
        assert!(matches!(classify("codex", &failed(), &s), WorkerOutcome::Crashed { .. }), "{:?}", classify("codex", &failed(), &s));
        // Codex's network words never classify a claude run.
        assert!(matches!(classify("claude", &failed(), &codex_errors(&["stream disconnected"])), WorkerOutcome::Crashed { .. }));
    }

    #[test]
    fn outcomes_serialize_with_a_snake_case_kind_tag() {
        let v = serde_json::to_value(WorkerOutcome::RateLimited { resets_at: Some(7) }).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "rate_limited", "resets_at": 7}));
        let v = serde_json::to_value(WorkerOutcome::ContextExhausted).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "context_exhausted"}));
    }

    const AGY_SUCCESS: &str = include_str!("../tests/fixtures/agy/success.jsonl");
    const AGY_DENIED: &str = include_str!("../tests/fixtures/agy/denied.jsonl");
    const AGY_INTERRUPTED: &str = include_str!("../tests/fixtures/agy/interrupted.jsonl");
    const AGY_PRINT_TIMEOUT: &str = include_str!("../tests/fixtures/agy/print_timeout.jsonl");
    const AGY_BAD_MODEL: &str = include_str!("../tests/fixtures/agy/bad_model.jsonl");

    fn agy_signals(fixture: &str) -> StreamSignals {
        let mut s = StreamSignals::default();
        for l in fixture.lines() {
            s.observe_agy(l);
        }
        s
    }

    fn agy_err(line_json: &str) -> StreamSignals {
        let mut s = StreamSignals::default();
        s.observe_agy_stderr(&format!("AGY_ERROR: {line_json}"));
        s
    }

    #[test]
    fn agy_success_fixture_signals() {
        let s = agy_signals(AGY_SUCCESS);
        assert_eq!(s.session_id.as_deref(), Some("conv-1"));
        assert_eq!(s.final_text.as_deref(), Some("ALPHA: I will read it.\nBETA: done.\n"));
        assert!(!s.is_error);
        assert_eq!(s.agy_finished.as_deref(), Some("stop"));
        assert!(s.agy_denied.is_empty());
        assert_eq!(classify("agy", &RunExit::Ok, &s), WorkerOutcome::Completed);
        // A failed run's result: an error flag, the finished reason, the partial response.
        let t = agy_signals(AGY_PRINT_TIMEOUT);
        assert!(t.is_error);
        assert_eq!(t.agy_finished.as_deref(), Some("print_timeout"));
        assert_eq!(t.final_text.as_deref(), Some("Working on"));
        let b = agy_signals(AGY_BAD_MODEL);
        assert!(b.is_error);
        assert_eq!(b.session_id, None, "an empty conversation id is no session");
    }

    #[test]
    fn agy_usage_counts_thinking_as_output() {
        let s = agy_signals(AGY_SUCCESS);
        assert_eq!((s.usage.input_tokens, s.usage.output_tokens), (100, 27));
        assert_eq!(s.usage.cost_usd, 0.0);
        assert_eq!(s.cost_usd, None);
    }

    #[test]
    fn empty_reply_with_denials_is_permission_denied() {
        let s = agy_signals(AGY_DENIED);
        assert_eq!(s.agy_denied, vec!["write_file (Edit)".to_string(), "command (Bash)".to_string()]);
        assert_eq!(
            classify("agy", &RunExit::Ok, &s),
            WorkerOutcome::PermissionDenied { detail: "write_file (Edit), command (Bash)".into() }
        );
        // A reply with text is not reclassified by denials.
        let mut ok = agy_signals(AGY_DENIED);
        ok.final_text = Some("I could not write it.".into());
        assert_eq!(classify("agy", &RunExit::Ok, &ok), WorkerOutcome::Completed);
    }

    #[test]
    fn agy_quota_error_is_rate_limited() {
        let s = agy_err(r#"{"short_error":"Quota exceeded for model","status":"RESOURCE_EXHAUSTED","retryable":false,"reason":"quota_exceeded"}"#);
        let e = s.agy_error.clone().unwrap();
        assert_eq!((e.status.as_str(), e.retryable, e.reason.as_str()), ("RESOURCE_EXHAUSTED", false, "quota_exceeded"));
        assert_eq!(e.short, "Quota exceeded for model");
        assert_eq!(classify("agy", &RunExit::Failed("x".into()), &s), WorkerOutcome::RateLimited { resets_at: None });
        let r = agy_err(r#"{"short_error":"slow down 429","status":"UNKNOWN","retryable":true,"reason":"x"}"#);
        assert_eq!(classify("agy", &RunExit::Failed("x".into()), &r), WorkerOutcome::RateLimited { resets_at: None });
    }

    #[test]
    fn agy_content_filter_block_is_reported() {
        // Gemini's content filter ends the run (exit 3) with this AGY_ERROR: no retry, no
        // sign-in, no rate limit; the filter's own words in the detail.
        let s = agy_err(
            r#"{"short_error":"The response was blocked by content safety filters.","status":"PERMISSION_DENIED","retryable":true,"reason":"quota_exceeded"}"#,
        );
        let want = WorkerOutcome::Crashed {
            detail: "Antigravity's content filter blocked the reply: The response was blocked by content safety filters.".into(),
        };
        assert_eq!(classify("agy", &RunExit::Failed("exit status 3".into()), &s), want);
        assert_eq!(
            agy_content_filter(&s).as_deref(),
            Some("Antigravity's content filter blocked the reply: The response was blocked by content safety filters.")
        );
        // The words may sit in the reason instead; matched in any case.
        let r = agy_err(r#"{"short_error":"","status":"UNKNOWN","retryable":false,"reason":"Blocked by content safety filters"}"#);
        assert_eq!(
            classify("agy", &RunExit::Failed("x".into()), &r),
            WorkerOutcome::Crashed { detail: "Antigravity's content filter blocked the reply: Blocked by content safety filters".into() }
        );
        // Only for agy, and only on a failed run; other errors keep their rows.
        assert!(!matches!(classify("claude", &RunExit::Failed("x".into()), &s), WorkerOutcome::Crashed { ref detail } if detail.contains("content filter")));
        assert_eq!(classify("agy", &RunExit::Ok, &agy_signals(AGY_SUCCESS)), WorkerOutcome::Completed);
        let quota = agy_err(r#"{"short_error":"Quota exceeded for model","status":"RESOURCE_EXHAUSTED","retryable":false,"reason":"quota_exceeded"}"#);
        assert_eq!(agy_content_filter(&quota), None);
        assert_eq!(agy_content_filter(&StreamSignals::default()), None);
    }

    #[test]
    fn agy_auth_error_is_auth_failure() {
        let s = agy_err(r#"{"short_error":"token expired","status":"UNAUTHENTICATED","retryable":false,"reason":"auth"}"#);
        assert!(matches!(classify("agy", &RunExit::Failed("x".into()), &s), WorkerOutcome::AuthFailure { .. }));
    }

    #[test]
    fn agy_retryable_error_is_offline() {
        let s = agy_err(r#"{"short_error":"backend unavailable","status":"UNAVAILABLE","retryable":true,"reason":"network"}"#);
        assert!(matches!(classify("agy", &RunExit::Failed("x".into()), &s), WorkerOutcome::Offline { .. }));
        // The print timeout is not retryable: it stays a crash with the transcript's words.
        let t = agy_err(r#"{"short_error":"print timeout after 6s","status":"DEADLINE_EXCEEDED","retryable":false,"reason":"print_timeout"}"#);
        assert!(matches!(classify("agy", &RunExit::Failed("boom".into()), &t), WorkerOutcome::Crashed { .. }));
        // Non-error stderr lines and bad JSON change nothing.
        let mut n = StreamSignals::default();
        n.observe_agy_stderr("[agy] print timeout after 6s");
        n.observe_agy_stderr("AGY_ERROR: not json");
        assert!(n.agy_error.is_none());
    }

    #[test]
    fn guard_refusals_classify_by_their_text() {
        let s = StreamSignals::default();
        let spawn = |m: &str| classify("agy", &RunExit::SpawnFailed(m.into()), &s);
        let hooks = "refusing to run agy: this project's /r/.agents/hooks.json would run commands inside an Antigravity run";
        assert_eq!(spawn(hooks), WorkerOutcome::HookBlocked { detail: hooks.into() });
        let auth = "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.";
        assert_eq!(spawn(auth), WorkerOutcome::AuthFailure { detail: auth.into() });
        let other = "refusing to run agy: Antigravity's safety check has not run yet";
        assert_eq!(spawn(other), WorkerOutcome::Crashed { detail: format!("did not start: {other}") });
        // Only for agy.
        assert!(matches!(classify("claude", &RunExit::SpawnFailed(hooks.into()), &s), WorkerOutcome::Crashed { .. }));
    }

    #[test]
    fn hooks_refusal_classifies_as_hook_blocked() {
        let s = StreamSignals::default();
        let m = "refusing to run agy: this project's /r/.agents/hooks.json would run commands inside an Antigravity run";
        assert!(matches!(classify("agy", &RunExit::SpawnFailed(m.into()), &s), WorkerOutcome::HookBlocked { .. }));
    }

    #[test]
    fn shadow_agent_refusal_classifies_as_hook_blocked() {
        let s = StreamSignals::default();
        let m = "refusing to run agy: this project's /r/.agents/agents/x.md would take the place of a Mezkaa agent";
        assert_eq!(classify("agy", &RunExit::SpawnFailed(m.into()), &s), WorkerOutcome::HookBlocked { detail: m.into() });
    }

    #[test]
    fn plugin_and_mcp_config_refusals_classify_as_hook_blocked() {
        let s = StreamSignals::default();
        for m in [
            "refusing to run agy: this project's /r/.agents/plugins would add its plugins, with their own hooks and MCP servers, to an Antigravity run",
            "refusing to run agy: this project's /r/.agents/plugins.json would add its plugins, with their own hooks and MCP servers, to an Antigravity run",
            "refusing to run agy: this project's /r/.agents/mcp_config.json would start MCP servers inside an Antigravity run",
        ] {
            assert_eq!(classify("agy", &RunExit::SpawnFailed(m.into()), &s), WorkerOutcome::HookBlocked { detail: m.into() });
        }
        // A folder that could not be checked is not the project's block: it did not start.
        let m = "refusing to run agy: this project's /r/.agents/agents could not be checked: Permission denied";
        assert!(matches!(classify("agy", &RunExit::SpawnFailed(m.into()), &s), WorkerOutcome::Crashed { .. }));
    }

    #[test]
    fn agy_interrupted_after_stop_is_cancelled() {
        let s = agy_signals(AGY_INTERRUPTED);
        assert!(s.is_error);
        assert_eq!(s.agy_finished.as_deref(), Some("interrupted"));
        assert_eq!(classify("agy", &RunExit::Cancelled, &s), WorkerOutcome::Cancelled);
    }
}
