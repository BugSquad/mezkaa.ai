//! Goal-directed exploration: drive a running app to a target screen and record
//! a self-validating Maestro flow (or a NeedsAttention reason) into the nav
//! graph. The four side-effecting operations are injected, so the loop, the flow
//! serialization, and the graph write are unit-tested with no device.

use crate::ui_driver::UiElement;
use std::path::Path;

/// One step of a recorded navigation flow. `InputParam` holds a Maestro param
/// name (e.g. a credential field) rendered as `${name}` so no secret value is
/// ever written to disk.
#[derive(Clone, Debug, PartialEq)]
pub enum FlowStep {
    Tap(String),
    Input(String),
    InputParam(String),
}

/// The source of a text fill. A `Credential` names a secret field; its value is
/// resolved and typed on-device but recorded in the flow only as a `${field}`
/// param. A `Literal` is an incidental value typed and recorded verbatim.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeValue {
    Literal(String),
    Credential(String),
}

/// One decision from the engine at a step of the search.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Tap the clickable element whose visible text is this.
    Tap { text: String },
    /// Type a text field: an incidental literal value or a resolved credential.
    Type { value: TypeValue },
    /// The engine believes the target screen is reached (confirmed against the
    /// signature before it is trusted).
    Arrived,
    /// No progress is possible from here.
    Stuck { reason: String },
}

/// The result of exploring toward one screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Reached,
    Failed { reason: String },
}

/// True when the target screen's signature marker is present on screen — the
/// objective arrival test (the engine's `Arrived` is only a hint).
pub fn signature_visible(els: &[UiElement], signature: &str) -> bool {
    let want = signature.trim();
    els.iter().any(|e| e.text.trim() == want || e.resource_id.trim() == want)
}

/// Escape a string for a double-quoted YAML/Maestro scalar: backslash first,
/// then double-quote, so an element label containing `"` or `\` stays one value.
fn yaml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Serialize a discovered flow path into a self-validating Maestro flow.
pub fn to_maestro_flow(package: &str, steps: &[FlowStep], signature: &str) -> String {
    let mut s = format!("appId: {package}\n---\n- launchApp\n");
    for step in steps {
        match step {
            FlowStep::Tap(t) => s.push_str(&format!("- tapOn: \"{}\"\n", yaml_escape(t))),
            FlowStep::Input(v) => s.push_str(&format!("- inputText: \"{}\"\n", yaml_escape(v))),
            FlowStep::InputParam(name) => s.push_str(&format!("- inputText: \"${{{name}}}\"\n")),
        }
    }
    s.push_str(&format!("- assertVisible: \"{}\"\n", yaml_escape(signature)));
    s
}

/// Injected side-effecting operations for one exploration. Mirrors the
/// `QcDeps`/`android.rs` closure-injection pattern so the loop is device-free
/// in tests.
pub struct ExploreDeps<'a> {
    pub launch: &'a mut dyn FnMut() -> Result<(), String>,
    pub dump: &'a mut dyn FnMut() -> Result<Vec<UiElement>, String>,
    pub tap_text: &'a mut dyn FnMut(&str) -> Result<(), String>,
    pub type_text: &'a mut dyn FnMut(&str) -> Result<(), String>,
    pub resolve_credential: &'a mut dyn FnMut(&str) -> Result<String, String>,
    pub decide: &'a mut dyn FnMut(&[UiElement], &[String]) -> Step,
}

/// Upper bound on taps before an exploration is declared failed — a runaway
/// guard, not a target.
pub const MAX_STEPS: usize = 12;

/// Drive the app toward the screen whose arrival marker is `signature`. Returns
/// the flow path taken and the outcome. Arrival is confirmed by the signature
/// actually being visible, never by the engine's word alone.
pub fn explore(signature: &str, deps: &mut ExploreDeps) -> (Vec<FlowStep>, Outcome) {
    let mut path: Vec<FlowStep> = Vec::new();
    let mut taps: Vec<String> = Vec::new();
    if let Err(e) = (deps.launch)() {
        return (path, Outcome::Failed { reason: format!("launch failed: {e}") });
    }
    for _ in 0..MAX_STEPS {
        let els = match (deps.dump)() {
            Ok(e) => e,
            Err(e) => return (path, Outcome::Failed { reason: format!("dump failed: {e}") }),
        };
        if signature_visible(&els, signature) {
            return (path, Outcome::Reached);
        }
        match (deps.decide)(&els, &taps) {
            Step::Tap { text } => {
                if let Err(e) = (deps.tap_text)(&text) {
                    return (path, Outcome::Failed { reason: format!("tap '{text}' failed: {e}") });
                }
                taps.push(text.clone());
                path.push(FlowStep::Tap(text));
            }
            Step::Type { value } => {
                let (to_type, recorded) = match value {
                    TypeValue::Literal(v) => (v.clone(), FlowStep::Input(v)),
                    TypeValue::Credential(field) => {
                        let secret = match (deps.resolve_credential)(&field) {
                            Ok(s) => s,
                            Err(_) => return (path, Outcome::Failed { reason: format!("missing credential: {field}") }),
                        };
                        (secret, FlowStep::InputParam(field))
                    }
                };
                if let Err(e) = (deps.type_text)(&to_type) {
                    return (path, Outcome::Failed { reason: format!("type failed: {e}") });
                }
                path.push(recorded);
            }
            Step::Arrived => {
                let els = match (deps.dump)() {
                    Ok(e) => e,
                    Err(e) => return (path, Outcome::Failed { reason: format!("dump failed: {e}") }),
                };
                return if signature_visible(&els, signature) {
                    (path, Outcome::Reached)
                } else {
                    (path, Outcome::Failed { reason: "engine claimed arrival but signature not visible".into() })
                };
            }
            Step::Stuck { reason } => return (path, Outcome::Failed { reason }),
        }
    }
    (path, Outcome::Failed { reason: "step budget exhausted".into() })
}

/// Persist an exploration result: on success, write the flow file and a `Ready`
/// graph node; on failure, a `NeedsAttention` node (no flow). The graph is the
/// durable record the QC path reads.
pub fn record_outcome(
    component_root: &Path,
    screen_key: &str,
    package: &str,
    signature: &str,
    steps: &[FlowStep],
    outcome: &Outcome,
) -> Result<(), String> {
    let mut graph = crate::nav_graph::load(component_root);
    let node = match outcome {
        Outcome::Reached => {
            let flow_rel = format!("qc/flows/{screen_key}.yaml");
            let abs = component_root.join(&flow_rel);
            if let Some(dir) = abs.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("create qc/flows dir: {e}"))?;
            }
            std::fs::write(&abs, to_maestro_flow(package, steps, signature))
                .map_err(|e| format!("write flow: {e}"))?;
            crate::nav_graph::ScreenNode {
                flow_path: flow_rel,
                signature: signature.to_string(),
                parent: None,
                status: crate::nav_graph::ScreenStatus::Ready,
            }
        }
        Outcome::Failed { reason } => crate::nav_graph::ScreenNode {
            flow_path: String::new(),
            signature: signature.to_string(),
            parent: None,
            status: crate::nav_graph::ScreenStatus::NeedsAttention { reason: reason.clone() },
        },
    };
    graph.screens.insert(screen_key.to_string(), node);
    crate::nav_graph::save(component_root, &graph)
}

/// Build the per-step prompt: the clickable elements on screen, the target and
/// its arrival signature, and the taps taken so far. The engine must answer with
/// exactly one JSON object (see `parse_step`).
pub fn build_decide_prompt(target: &str, signature: &str, els: &[UiElement], history: &[String]) -> String {
    let clickables: Vec<String> = els.iter()
        .filter(|e| e.clickable && !e.text.trim().is_empty())
        .map(|e| format!("  - \"{}\"", e.text.trim()))
        .collect();
    let hist = if history.is_empty() { "(none yet)".to_string() } else { history.join(" -> ") };
    format!(
        "You are navigating an app to reach the screen \"{target}\".\n\
You know you have arrived when the marker \"{signature}\" is visible.\n\
Taps so far: {hist}\n\
Clickable elements currently on screen:\n{}\n\n\
Reply with EXACTLY one JSON object, no prose:\n\
  {{\"action\":\"tap\",\"text\":\"<one of the elements above>\"}}  to tap toward the target\n\
  {{\"action\":\"type\",\"kind\":\"literal\",\"text\":\"<value>\"}}  to type an incidental field value\n\
  {{\"action\":\"type\",\"kind\":\"credential\",\"field\":\"<name>\"}}  to fill a login/password field from the test account\n\
  {{\"action\":\"arrived\"}}  if the target screen is already shown\n\
  {{\"action\":\"stuck\",\"reason\":\"<why>\"}}  if no element makes progress\n\
Never submit a form that creates, updates, deletes, or pays — if the only way forward is such a submit, reply stuck.\n",
        if clickables.is_empty() { "  (none)".to_string() } else { clickables.join("\n") }
    )
}

/// Parse the engine's JSON reply into a `Step`. Scans for the first `{`…`}` so a
/// reply wrapped in prose/code-fences still parses. Any deviation from the three
/// known shapes fails closed to `Stuck` — the loop treats a garbled engine as a
/// dead end rather than tapping blindly.
pub fn parse_step(reply: &str) -> Step {
    let stuck = || Step::Stuck { reason: "unparseable engine reply".into() };
    let (Some(start), Some(end)) = (reply.find('{'), reply.rfind('}')) else { return stuck() };
    if end < start {
        return stuck();
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&reply[start..=end]) else { return stuck() };
    match v.get("action").and_then(|a| a.as_str()) {
        Some("tap") => match v.get("text").and_then(|t| t.as_str()) {
            Some(t) if !t.trim().is_empty() => Step::Tap { text: t.to_string() },
            _ => stuck(),
        },
        Some("type") => match v.get("kind").and_then(|k| k.as_str()) {
            Some("literal") => match v.get("text").and_then(|t| t.as_str()) {
                Some(t) if !t.trim().is_empty() => Step::Type { value: TypeValue::Literal(t.to_string()) },
                _ => stuck(),
            },
            Some("credential") => match v.get("field").and_then(|f| f.as_str()) {
                Some(f) if !f.trim().is_empty() => Step::Type { value: TypeValue::Credential(f.to_string()) },
                _ => stuck(),
            },
            _ => stuck(),
        },
        Some("arrived") => Step::Arrived,
        Some("stuck") => Step::Stuck {
            reason: v.get("reason").and_then(|r| r.as_str()).unwrap_or("engine reported stuck").to_string(),
        },
        _ => stuck(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Build deps from scripted engine decisions and a scripted sequence of dumps.
    // `dumps` yields one element-list per dump() call (last one repeats).
    struct Script {
        decisions: std::cell::RefCell<std::collections::VecDeque<Step>>,
        dumps: std::cell::RefCell<std::collections::VecDeque<Vec<UiElement>>>,
        taps: std::cell::RefCell<Vec<String>>,
        launched: std::cell::RefCell<bool>,
    }

    fn run_script(sig: &str, dumps: Vec<Vec<UiElement>>, decisions: Vec<Step>) -> (Vec<FlowStep>, Outcome, Vec<String>, bool) {
        let s = Script {
            decisions: std::cell::RefCell::new(decisions.into()),
            dumps: std::cell::RefCell::new(dumps.into()),
            taps: std::cell::RefCell::new(vec![]),
            launched: std::cell::RefCell::new(false),
        };
        let mut launch = || { *s.launched.borrow_mut() = true; Ok(()) };
        let mut dump = || {
            let mut d = s.dumps.borrow_mut();
            Ok(if d.len() > 1 { d.pop_front().unwrap() } else { d.front().cloned().unwrap_or_default() })
        };
        let mut tap_text = |t: &str| { s.taps.borrow_mut().push(t.to_string()); Ok(()) };
        let mut type_text = |_t: &str| Ok(());
        let mut resolve_credential = |_f: &str| Ok(String::new());
        let mut decide = |_els: &[UiElement], _hist: &[String]| s.decisions.borrow_mut().pop_front().unwrap_or(Step::Stuck { reason: "no more scripted decisions".into() });
        let mut deps = ExploreDeps { launch: &mut launch, dump: &mut dump, tap_text: &mut tap_text,
            type_text: &mut type_text, resolve_credential: &mut resolve_credential, decide: &mut decide };
        let (path, outcome) = explore(sig, &mut deps);
        let taps_vec = s.taps.borrow().clone();
        let launched = *s.launched.borrow();
        (path, outcome, taps_vec, launched)
    }

    fn el(text: &str, rid: &str) -> UiElement {
        UiElement { text: text.into(), resource_id: rid.into(), class: String::new(),
            bounds: (0, 0, 1, 1), clickable: true }
    }

    #[test]
    fn signature_visible_matches_text_or_resource_id() {
        let els = vec![el("Inbox", "com.x:id/list"), el("", "com.x:id/notif_title")];
        assert!(signature_visible(&els, "Inbox"), "matches visible text");
        assert!(signature_visible(&els, "com.x:id/notif_title"), "matches resource-id");
        assert!(signature_visible(&els, "  Inbox  "), "signature is trimmed");
        assert!(!signature_visible(&els, "Missing"));
        assert!(!signature_visible(&[], "Inbox"));
    }

    #[test]
    fn to_maestro_flow_emits_appid_launch_taps_and_terminal_assert() {
        let flow = to_maestro_flow("com.lumen", &[FlowStep::Tap("Menu".into()), FlowStep::Tap("Notifications".into())], "Inbox");
        let expected = "appId: com.lumen\n---\n- launchApp\n- tapOn: \"Menu\"\n- tapOn: \"Notifications\"\n- assertVisible: \"Inbox\"\n";
        assert_eq!(flow, expected);
    }

    #[test]
    fn to_maestro_flow_with_no_taps_is_launch_then_assert() {
        let flow = to_maestro_flow("com.lumen", &[], "Home");
        assert_eq!(flow, "appId: com.lumen\n---\n- launchApp\n- assertVisible: \"Home\"\n");
    }

    #[test]
    fn to_maestro_flow_renders_input_literal_and_credential_param() {
        let steps = vec![
            FlowStep::Tap("Email".into()),
            FlowStep::Input("user@test.dev".into()),
            FlowStep::Tap("Password".into()),
            FlowStep::InputParam("password".into()),
            FlowStep::Tap("Log in".into()),
        ];
        let flow = to_maestro_flow("com.lumen", &steps, "Home");
        assert_eq!(flow,
            "appId: com.lumen\n---\n- launchApp\n\
- tapOn: \"Email\"\n- inputText: \"user@test.dev\"\n\
- tapOn: \"Password\"\n- inputText: \"${password}\"\n\
- tapOn: \"Log in\"\n- assertVisible: \"Home\"\n");
        assert!(!flow.contains("secret"), "the param name, never a secret value, is written");
    }

    #[test]
    fn explore_taps_to_the_target_and_reaches_on_signature() {
        // dump1: home (no sig). tap "Notifications". dump2: target (sig "Inbox" visible).
        let (path, outcome, taps, launched) = run_script(
            "Inbox",
            vec![vec![el("Notifications", "")], vec![el("Inbox", "")]],
            vec![Step::Tap { text: "Notifications".into() }],
        );
        assert!(launched, "app is launched first");
        assert_eq!(taps, vec!["Notifications"], "the decided tap was issued");
        assert_eq!(path, vec![FlowStep::Tap("Notifications".into())], "the path records the taps");
        assert_eq!(outcome, Outcome::Reached);
    }

    #[test]
    fn explore_reaches_immediately_when_signature_is_already_visible() {
        let (path, outcome, taps, _) = run_script("Home", vec![vec![el("Home", "")]], vec![]);
        assert!(taps.is_empty(), "no taps needed");
        assert!(path.is_empty());
        assert_eq!(outcome, Outcome::Reached);
    }

    #[test]
    fn explore_fails_when_engine_claims_arrival_but_signature_absent() {
        // Never shows the signature; engine lies with Arrived.
        let (_p, outcome, _t, _) = run_script("Inbox", vec![vec![el("Home", "")]], vec![Step::Arrived]);
        assert_eq!(outcome, Outcome::Failed { reason: "engine claimed arrival but signature not visible".into() });
    }

    #[test]
    fn explore_fails_on_stuck() {
        let (_p, outcome, _t, _) = run_script("Inbox", vec![vec![el("Home", "")]], vec![Step::Stuck { reason: "dead end".into() }]);
        assert_eq!(outcome, Outcome::Failed { reason: "dead end".into() });
    }

    #[test]
    fn explore_fails_when_the_step_budget_is_exhausted() {
        // Never reaches; engine keeps tapping. Signature never appears.
        let dumps = vec![vec![el("Loop", "")]];
        let decisions = (0..MAX_STEPS + 2).map(|_| Step::Tap { text: "Loop".into() }).collect();
        let (_p, outcome, taps, _) = run_script("Inbox", dumps, decisions);
        assert_eq!(outcome, Outcome::Failed { reason: "step budget exhausted".into() });
        assert_eq!(taps.len(), MAX_STEPS, "stops tapping at the budget");
    }

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_explore_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn record_outcome_reached_writes_flow_file_and_ready_node() {
        let root = tmp("reached");
        record_outcome(&root, "notifications-list", "com.lumen", "Inbox",
            &[FlowStep::Tap("Notifications".into())], &Outcome::Reached).unwrap();

        // Flow file exists with the serialized content.
        let flow = std::fs::read_to_string(root.join("qc/flows/notifications-list.yaml")).unwrap();
        assert_eq!(flow, to_maestro_flow("com.lumen", &[FlowStep::Tap("Notifications".into())], "Inbox"));

        // Graph has a Ready node pointing at it.
        let g = crate::nav_graph::load(&root);
        let node = g.screens.get("notifications-list").unwrap();
        assert_eq!(node.flow_path, "qc/flows/notifications-list.yaml");
        assert_eq!(node.signature, "Inbox");
        assert_eq!(node.status, crate::nav_graph::ScreenStatus::Ready);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn record_outcome_failed_writes_needs_attention_and_no_flow() {
        let root = tmp("failed");
        record_outcome(&root, "destination-details", "com.lumen", "Overview",
            &[], &Outcome::Failed { reason: "no seeded destination".into() }).unwrap();

        assert!(!root.join("qc/flows/destination-details.yaml").exists(), "no flow written on failure");
        let g = crate::nav_graph::load(&root);
        let node = g.screens.get("destination-details").unwrap();
        assert_eq!(node.status, crate::nav_graph::ScreenStatus::NeedsAttention { reason: "no seeded destination".into() });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_step_reads_each_action() {
        assert_eq!(parse_step(r#"{"action":"tap","text":"Notifications"}"#), Step::Tap { text: "Notifications".into() });
        assert_eq!(parse_step(r#"{"action":"arrived"}"#), Step::Arrived);
        assert_eq!(parse_step(r#"{"action":"stuck","reason":"no path"}"#), Step::Stuck { reason: "no path".into() });
    }

    #[test]
    fn parse_step_tolerates_prose_and_code_fences() {
        let reply = "Sure!\n```json\n{\"action\": \"tap\", \"text\": \"Menu\"}\n```\n";
        assert_eq!(parse_step(reply), Step::Tap { text: "Menu".into() });
    }

    #[test]
    fn parse_step_fails_closed_on_junk() {
        assert_eq!(parse_step("not json"), Step::Stuck { reason: "unparseable engine reply".into() });
        assert_eq!(parse_step(r#"{"action":"fly"}"#), Step::Stuck { reason: "unparseable engine reply".into() });
        assert_eq!(parse_step(r#"{"action":"tap"}"#), Step::Stuck { reason: "unparseable engine reply".into() }, "tap needs text");
    }

    #[test]
    fn build_decide_prompt_lists_clickables_target_and_history() {
        let els = vec![
            UiElement { text: "Menu".into(), resource_id: String::new(), class: String::new(), bounds: (0,0,1,1), clickable: true },
            UiElement { text: "ignored non-clickable".into(), resource_id: String::new(), class: String::new(), bounds: (0,0,1,1), clickable: false },
        ];
        let p = build_decide_prompt("Notifications / List", "Inbox", &els, &["Home".into()]);
        assert!(p.contains("Notifications / List"), "names the target");
        assert!(p.contains("Inbox"), "names the signature");
        assert!(p.contains("Menu"), "lists the clickable element");
        assert!(!p.contains("ignored non-clickable"), "omits non-clickable elements");
        assert!(p.contains("Home"), "shows tap history");
        assert!(p.contains("\"action\""), "instructs the JSON reply shape");
    }

    #[test]
    fn to_maestro_flow_escapes_quotes_and_backslashes_in_text() {
        let flow = to_maestro_flow("com.x", &[FlowStep::Tap(r#"Say "hi""#.to_string())], r#"back\slash"#);
        assert_eq!(
            flow,
            "appId: com.x\n---\n- launchApp\n- tapOn: \"Say \\\"hi\\\"\"\n- assertVisible: \"back\\\\slash\"\n"
        );
    }

    #[test]
    fn parse_step_stuck_without_reason_uses_a_default() {
        assert_eq!(parse_step(r#"{"action":"stuck"}"#), Step::Stuck { reason: "engine reported stuck".into() });
    }

    #[test]
    fn parse_step_reads_type_literal_and_credential() {
        assert_eq!(parse_step(r#"{"action":"type","kind":"literal","text":"Test User"}"#),
            Step::Type { value: TypeValue::Literal("Test User".into()) });
        assert_eq!(parse_step(r#"{"action":"type","kind":"credential","field":"password"}"#),
            Step::Type { value: TypeValue::Credential("password".into()) });
        // missing text / field / unknown kind -> fail closed
        assert_eq!(parse_step(r#"{"action":"type","kind":"literal"}"#), Step::Stuck { reason: "unparseable engine reply".into() });
        assert_eq!(parse_step(r#"{"action":"type","kind":"credential"}"#), Step::Stuck { reason: "unparseable engine reply".into() });
        assert_eq!(parse_step(r#"{"action":"type","kind":"guess"}"#), Step::Stuck { reason: "unparseable engine reply".into() });
    }

    #[test]
    fn build_decide_prompt_offers_type_and_forbids_mutating_submit() {
        let p = build_decide_prompt("Login", "Home", &[], &[]);
        assert!(p.contains("\"type\""), "offers the type action");
        assert!(p.contains("credential"), "mentions credential fills");
        assert!(p.to_lowercase().contains("do not") || p.to_lowercase().contains("never"), "forbids something");
        assert!(p.to_lowercase().contains("submit") || p.to_lowercase().contains("create") || p.to_lowercase().contains("delete"),
            "warns about state-changing submits");
    }

    // The loop resolves a credential to a real value on device but records only the param.
    #[test]
    fn explore_type_credential_injects_secret_but_records_param() {
        // Screen never shows sig until after we "log in": dump1 login (no sig), then Home.
        let dumps = vec![vec![el("Password", "")], vec![el("Home", "")]];
        let decisions = vec![Step::Type { value: TypeValue::Credential("password".into()) }];
        let mut d = std::collections::VecDeque::from(dumps);
        let mut decq = std::collections::VecDeque::from(decisions);
        let typed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(vec![]);
        let mut launch = || Ok(());
        let mut dump = || Ok(if d.len() > 1 { d.pop_front().unwrap() } else { d.front().cloned().unwrap_or_default() });
        let mut tap_text = |_t: &str| Ok(());
        let mut type_text = |t: &str| { typed.borrow_mut().push(t.to_string()); Ok(()) };
        let mut resolve_credential = |field: &str| { assert_eq!(field, "password"); Ok("s3cr3t".to_string()) };
        let mut decide = |_e: &[UiElement], _h: &[String]| decq.pop_front().unwrap_or(Step::Stuck { reason: "x".into() });
        let mut deps = ExploreDeps { launch: &mut launch, dump: &mut dump, tap_text: &mut tap_text,
            type_text: &mut type_text, resolve_credential: &mut resolve_credential, decide: &mut decide };
        let (path, outcome) = explore("Home", &mut deps);
        assert_eq!(outcome, Outcome::Reached);
        assert_eq!(typed.borrow().clone(), vec!["s3cr3t"], "the real secret was typed on device");
        assert_eq!(path, vec![FlowStep::InputParam("password".into())], "but the flow records only the ${{param}}");
    }

    #[test]
    fn explore_type_missing_credential_fails() {
        let mut launch = || Ok(());
        let mut dump = || Ok(vec![el("Password", "")]);
        let mut tap_text = |_t: &str| Ok(());
        let mut type_text = |_t: &str| Ok(());
        let mut resolve_credential = |_f: &str| Err("no test account configured".to_string());
        let mut once = std::collections::VecDeque::from(vec![Step::Type { value: TypeValue::Credential("password".into()) }]);
        let mut decide = |_e: &[UiElement], _h: &[String]| once.pop_front().unwrap_or(Step::Stuck { reason: "x".into() });
        let mut deps = ExploreDeps { launch: &mut launch, dump: &mut dump, tap_text: &mut tap_text,
            type_text: &mut type_text, resolve_credential: &mut resolve_credential, decide: &mut decide };
        let (_p, outcome) = explore("Home", &mut deps);
        assert_eq!(outcome, Outcome::Failed { reason: "missing credential: password".into() });
    }
}
