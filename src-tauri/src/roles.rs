//! The Primary/Secondary/Judge role triad: a global, multi-model pipeline
//! config. Each role binds to an engine + model. `model == ""` means "engine
//! default" (the adapter omits the model flag). Primary and Secondary must be
//! different engines (the locked "reviewer ≠ author" rule).

use serde::{Deserialize, Serialize};
use crate::db;

pub const KNOWN_ENGINES: &[&str] = &["claude", "codex", "agy"];

/// The name the user sees for an engine id.
pub fn engine_label(engine: &str) -> &str {
    match engine {
        "claude" => "Claude",
        "codex" => "Codex",
        "agy" => "Antigravity",
        other => other,
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RoleBinding {
    pub engine: String,
    #[serde(default)]
    pub model: String,
}

impl RoleBinding {
    fn new(engine: &str) -> Self {
        Self { engine: engine.to_string(), model: String::new() }
    }
}

fn default_intake() -> RoleBinding {
    // Cheap clarify-and-restructure task; claude is a reasonable default and is
    // resolved against availability at import time anyway.
    RoleBinding::new("claude")
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RolePipeline {
    pub primary: RoleBinding,
    pub secondary: RoleBinding,
    pub judge: RoleBinding,
    #[serde(default = "default_intake")]
    pub intake: RoleBinding,
}

impl Default for RolePipeline {
    fn default() -> Self {
        Self {
            primary: RoleBinding::new("codex"),
            secondary: RoleBinding::new("claude"),
            judge: RoleBinding::new("claude"),
            intake: default_intake(),
        }
    }
}

/// Validate a pipeline: every engine known, and Primary ≠ Secondary.
pub fn validate(p: &RolePipeline) -> Result<(), String> {
    for (role, b) in [
        ("primary", &p.primary),
        ("secondary", &p.secondary),
        ("judge", &p.judge),
        ("intake", &p.intake),
    ] {
        if !KNOWN_ENGINES.contains(&b.engine.as_str()) {
            return Err(format!("unknown engine '{}' for {role}", b.engine));
        }
    }
    if p.primary.engine == p.secondary.engine {
        return Err("primary and secondary must be different engines".to_string());
    }
    Ok(())
}

pub const PIPELINE_KEY: &str = "role_pipeline";

/// Load the global pipeline from app_state, or the default if never set.
pub fn load_pipeline(conn: &rusqlite::Connection) -> Result<RolePipeline, String> {
    match db::get_app_state(conn, PIPELINE_KEY)? {
        Some(json) => {
            let mut p: RolePipeline = serde_json::from_str(&json).map_err(|e| format!("corrupt role_pipeline: {e}"))?;
            // Gemini CLI is gone: a stored `gemini` binding takes the default's for its slot.
            let d = RolePipeline::default();
            for (b, def) in [(&mut p.primary, d.primary), (&mut p.secondary, d.secondary), (&mut p.judge, d.judge), (&mut p.intake, d.intake)] {
                if b.engine == "gemini" {
                    *b = def;
                }
            }
            // The pipeline's rule: Primary differs from Secondary.
            if p.primary.engine == p.secondary.engine {
                if let Some(e) = KNOWN_ENGINES.iter().find(|e| **e != p.primary.engine) {
                    p.secondary = RoleBinding::new(e);
                }
            }
            Ok(p)
        }
        None => Ok(RolePipeline::default()),
    }
}

/// Validate then persist the global pipeline as JSON in app_state.
pub fn save_pipeline(conn: &rusqlite::Connection, p: &RolePipeline) -> Result<(), String> {
    validate(p)?;
    let json = serde_json::to_string(p).map_err(|e| e.to_string())?;
    db::set_app_state(conn, PIPELINE_KEY, &json)
}

/// A logged engine swap made because the configured engine was unavailable.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Substitution {
    pub role: String,
    pub from: String,
    pub to: String,
}

/// A pipeline whose roles have been resolved against currently-available
/// engines, with any substitutions recorded. Primary ≠ Secondary is preserved.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ResolvedPipeline {
    pub primary: RoleBinding,
    pub secondary: RoleBinding,
    pub judge: RoleBinding,
    pub substitutions: Vec<Substitution>,
}

/// Resolve each role against `available` engines. A role whose engine is
/// available is kept as-is. Otherwise it is substituted with the first
/// available engine that satisfies the constraints (Secondary must differ from
/// the resolved Primary); on substitution the model resets to "" (engine
/// default, since the model id is engine-specific). Errors if a role cannot be
/// filled.
#[allow(dead_code)] // the brief resolves from the engine roles now; Task 8 removes the old pipeline
pub fn resolve(p: &RolePipeline, available: &[String]) -> Result<ResolvedPipeline, String> {
    let has = |e: &str| available.iter().any(|a| a == e);
    let mut subs = Vec::new();

    // Primary: keep if available, else first available engine.
    let primary = if has(&p.primary.engine) {
        p.primary.clone()
    } else {
        let to = available.first().ok_or("no engine available for primary")?;
        subs.push(Substitution { role: "primary".into(), from: p.primary.engine.clone(), to: to.clone() });
        RoleBinding::new(to)
    };

    // Secondary: keep if available AND different from resolved primary, else
    // first available engine that differs from the resolved primary.
    let secondary = if has(&p.secondary.engine) && p.secondary.engine != primary.engine {
        p.secondary.clone()
    } else {
        let to = available
            .iter()
            .find(|e| **e != primary.engine)
            .ok_or("need a second distinct engine for secondary")?;
        subs.push(Substitution { role: "secondary".into(), from: p.secondary.engine.clone(), to: to.clone() });
        RoleBinding::new(to)
    };

    // Judge: keep if available (may equal primary/secondary), else first available.
    let judge = if has(&p.judge.engine) {
        p.judge.clone()
    } else {
        let to = available.first().ok_or("no engine available for judge")?;
        subs.push(Substitution { role: "judge".into(), from: p.judge.engine.clone(), to: to.clone() });
        RoleBinding::new(to)
    };

    Ok(ResolvedPipeline { primary, secondary, judge, substitutions: subs })
}

/// The brief's pipeline from the engine roles: Primary is the Orchestrator,
/// Secondary the Munazir, Judge the Orchestrator, all on the engine's default
/// model. The same engine in Primary and Secondary is allowed (each stage runs
/// in a fresh session); `preflight::same_engine_info` says so.
pub fn pipeline_from_roles(r: &crate::orchestrator::Roles) -> ResolvedPipeline {
    ResolvedPipeline {
        primary: RoleBinding::new(&r.orchestrator),
        secondary: RoleBinding::new(&r.munazir),
        judge: RoleBinding::new(&r.orchestrator),
        substitutions: Vec::new(),
    }
}

/// The Trello intake binding: the Orchestrator's engine on its default model,
/// or `None` when no engine is available (the import then maps mechanically).
pub fn intake_from_roles(r: &crate::orchestrator::Roles) -> Option<RoleBinding> {
    if r.orchestrator.is_empty() { None } else { Some(RoleBinding::new(&r.orchestrator)) }
}

/// Resolve just the Intake role against available engines: keep the configured
/// engine if it's available, else fall back to the first available engine
/// (model reset to default, since model ids are engine-specific). Returns `None`
/// when no engine is available at all — the import then falls back to mechanical
/// mapping and flags the stories `enhancement-unavailable`.
#[allow(dead_code)] // wired up by a later task (AI intake routing through the Router)
pub fn resolve_intake(p: &RolePipeline, available: &[String]) -> Option<RoleBinding> {
    if available.iter().any(|a| *a == p.intake.engine) {
        Some(p.intake.clone())
    } else {
        available.first().map(|e| RoleBinding::new(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid_and_distinct() {
        let p = RolePipeline::default();
        assert!(validate(&p).is_ok());
        assert_ne!(p.primary.engine, p.secondary.engine);
    }

    #[test]
    fn rejects_primary_equals_secondary() {
        let mut p = RolePipeline::default();
        p.secondary = RoleBinding::new("codex"); // same as primary
        assert!(validate(&p).unwrap_err().contains("different engines"));
    }

    #[test]
    fn rejects_unknown_engine() {
        let mut p = RolePipeline::default();
        p.judge = RoleBinding::new("bard");
        assert!(validate(&p).unwrap_err().contains("unknown engine"));
    }

    #[test]
    fn round_trips_through_json() {
        let p = RolePipeline::default();
        let text = serde_json::to_string(&p).unwrap();
        let back: RolePipeline = serde_json::from_str(&text).unwrap();
        assert_eq!(p, back);
    }

    #[test]
    fn model_defaults_to_empty_when_absent() {
        let b: RoleBinding = serde_json::from_str(r#"{"engine":"claude"}"#).unwrap();
        assert_eq!(b.model, "");
    }

    fn avail(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn default_pipeline_has_intake_and_validates() {
        let p = RolePipeline::default();
        assert_eq!(p.intake.engine, "claude");
        assert!(validate(&p).is_ok());
    }

    #[test]
    fn pipeline_without_intake_key_defaults_it() {
        // A pipeline persisted before Intake existed must still deserialize.
        let json = r#"{"primary":{"engine":"codex"},"secondary":{"engine":"claude"},"judge":{"engine":"agy"}}"#;
        let p: RolePipeline = serde_json::from_str(json).unwrap();
        assert_eq!(p.intake.engine, "claude");
    }

    fn roles3(o: &str, m: &str) -> crate::orchestrator::Roles {
        crate::orchestrator::Roles { orchestrator: o.into(), munazir: m.into(), ..Default::default() }
    }

    #[test]
    fn pipeline_from_roles_maps_orchestrator_munazir_orchestrator() {
        let p = pipeline_from_roles(&roles3("codex", "claude"));
        assert_eq!(p.primary, RoleBinding { engine: "codex".into(), model: "".into() });
        assert_eq!(p.secondary, RoleBinding { engine: "claude".into(), model: "".into() });
        assert_eq!(p.judge, RoleBinding { engine: "codex".into(), model: "".into() });
        assert!(p.substitutions.is_empty());
    }

    #[test]
    fn pipeline_from_roles_allows_same_engine() {
        let p = pipeline_from_roles(&roles3("claude", "claude"));
        assert_eq!((p.primary.engine.as_str(), p.secondary.engine.as_str()), ("claude", "claude"));
    }

    #[test]
    fn intake_uses_the_orchestrator_engine() {
        assert_eq!(intake_from_roles(&roles3("codex", "claude")).unwrap().engine, "codex");
        assert!(intake_from_roles(&roles3("", "")).is_none());
    }

    #[test]
    fn resolve_intake_keeps_or_substitutes_or_none() {
        let p = RolePipeline::default(); // intake claude
        assert_eq!(resolve_intake(&p, &avail(&["claude", "codex"])).unwrap().engine, "claude");
        // claude unavailable → first available
        let sub = resolve_intake(&p, &avail(&["agy"])).unwrap();
        assert_eq!(sub.engine, "agy");
        // nothing available → None
        assert!(resolve_intake(&p, &avail(&[])).is_none());
    }

    #[test]
    fn all_available_keeps_bindings_and_records_no_subs() {
        let p = RolePipeline::default(); // codex / claude / claude
        let r = resolve(&p, &avail(&["claude", "codex", "agy"])).unwrap();
        assert_eq!(r.primary.engine, "codex");
        assert_eq!(r.secondary.engine, "claude");
        assert_eq!(r.judge.engine, "claude");
        assert!(r.substitutions.is_empty());
    }

    #[test]
    fn substitutes_unavailable_primary_and_records_it() {
        let p = RolePipeline::default(); // primary codex
        let r = resolve(&p, &avail(&["claude", "agy"])).unwrap();
        assert_ne!(r.primary.engine, "codex");
        assert_ne!(r.primary.engine, r.secondary.engine, "primary must stay distinct from secondary");
        assert!(r.substitutions.iter().any(|s| s.role == "primary" && s.from == "codex"));
    }

    #[test]
    fn substituted_role_resets_model_to_default() {
        let mut p = RolePipeline::default();
        p.primary = RoleBinding { engine: "codex".into(), model: "gpt-x".into() };
        let r = resolve(&p, &avail(&["claude", "agy"])).unwrap();
        assert_eq!(r.primary.model, "", "substituted engine drops the old model id");
    }

    #[test]
    fn errors_when_only_one_engine_available() {
        let p = RolePipeline::default();
        let err = resolve(&p, &avail(&["claude"])).unwrap_err();
        assert!(err.contains("second distinct engine"));
    }

    #[test]
    fn errors_when_no_engine_available() {
        let p = RolePipeline::default();
        assert!(resolve(&p, &avail(&[])).is_err());
    }

    fn mem() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        c
    }

    #[test]
    fn known_engines_are_claude_codex_agy() {
        assert_eq!(KNOWN_ENGINES, &["claude", "codex", "agy"]);
    }

    #[test]
    fn engine_label_names_antigravity() {
        assert_eq!(engine_label("claude"), "Claude");
        assert_eq!(engine_label("codex"), "Codex");
        assert_eq!(engine_label("agy"), "Antigravity");
        assert_eq!(engine_label("zed"), "zed");
    }

    #[test]
    fn pipeline_gemini_judge_becomes_default() {
        let c = mem();
        let json = r#"{"primary":{"engine":"gemini","model":"m"},"secondary":{"engine":"claude"},"judge":{"engine":"gemini"},"intake":{"engine":"gemini"}}"#;
        crate::db::set_app_state(&c, PIPELINE_KEY, json).unwrap();
        let p = load_pipeline(&c).unwrap();
        let d = RolePipeline::default();
        assert_eq!(p.judge, d.judge);
        assert_eq!(p.judge.engine, "claude", "the default Judge is claude");
        assert_eq!(p.primary, d.primary);
        assert_eq!(p.intake, d.intake);
        assert_eq!(p.secondary.engine, "claude");
    }

    #[test]
    fn pipeline_gemini_primary_does_not_collide_with_secondary() {
        let c = mem();
        let json = r#"{"primary":{"engine":"gemini"},"secondary":{"engine":"codex"},"judge":{"engine":"claude"}}"#;
        crate::db::set_app_state(&c, PIPELINE_KEY, json).unwrap();
        let p = load_pipeline(&c).unwrap();
        assert_eq!(p.primary.engine, "codex");
        assert_eq!(p.secondary.engine, "claude", "first known engine that differs");
        assert!(validate(&p).is_ok());
    }

    #[test]
    fn load_returns_default_when_unset() {
        let c = mem();
        assert_eq!(load_pipeline(&c).unwrap(), RolePipeline::default());
    }

    #[test]
    fn save_then_load_round_trips() {
        let c = mem();
        let mut p = RolePipeline::default();
        p.judge = RoleBinding { engine: "claude".into(), model: "opus".into() };
        save_pipeline(&c, &p).unwrap();
        assert_eq!(load_pipeline(&c).unwrap(), p);
    }

    #[test]
    fn save_rejects_invalid_pipeline() {
        let c = mem();
        let mut p = RolePipeline::default();
        p.secondary = RoleBinding::new("codex"); // == primary
        assert!(save_pipeline(&c, &p).is_err());
        // nothing persisted → still default
        assert_eq!(load_pipeline(&c).unwrap(), RolePipeline::default());
    }
}
