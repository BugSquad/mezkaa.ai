//! Engine roles for a build run: which engine is the Orchestrator, which is
//! the Munazir, which engines may implement (author, fix, repair) and which
//! may review. Global defaults live in SQLite `app_state` (`load`/`save`); a
//! component's `[orchestrator]` may override any role. `resolve` combines the
//! two once at Start over the authenticated engines, per role project →
//! global → default; the Planner and recovery
//! then pick engines only within the resolved sets (`orchestrator::Caps`).

use crate::config::OrchestratorSettings;
use crate::db;
use crate::orchestrator::Roles;
use serde::{Deserialize, Serialize};

/// The global roles. Every field defaults to empty, and empty means "default
/// behaviour" (see `resolve`).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct EngineRoles {
    #[serde(default)]
    pub orchestrator: String,
    #[serde(default)]
    pub munazir: String,
    /// The engine that answers in Chat. Takes no part in a run.
    #[serde(default)]
    pub mohawer: String,
    /// The engine that researches the Roadmap. "" = the Orchestrator.
    #[serde(default)]
    pub bahes: String,
    /// The engine that challenges the Roadmap's draft. "" = the Munazir.
    #[serde(default)]
    pub naqed: String,
    #[serde(default)]
    pub implementers: Vec<String>,
    #[serde(default)]
    pub reviewers: Vec<String>,
}

pub const ENGINE_ROLES_KEY: &str = "engine_roles";

/// Every issue with `r`, at once: an unknown engine in any role, a duplicate
/// in a list.
pub fn validate(r: &EngineRoles) -> Result<(), String> {
    let known = |e: &str| crate::roles::KNOWN_ENGINES.contains(&e);
    let mut errs = Vec::new();
    for (role, e) in [("orchestrator", &r.orchestrator), ("munazir", &r.munazir)] {
        if !e.is_empty() && !known(e) {
            errs.push(format!("unknown engine '{e}' for {role}"));
        }
    }
    if !r.mohawer.is_empty() && !known(&r.mohawer) {
        errs.push(format!("unknown engine '{}' for mohawer", r.mohawer));
    }
    for (role, e) in [("bahes", &r.bahes), ("naqed", &r.naqed)] {
        if !e.is_empty() && !known(e) {
            errs.push(format!("unknown engine '{e}' for {role}"));
        }
    }
    for (role, list) in [("implementers", &r.implementers), ("reviewers", &r.reviewers)] {
        for (i, e) in list.iter().enumerate() {
            if !known(e) {
                errs.push(format!("unknown engine '{e}' in {role}"));
            }
            if list[..i].contains(e) {
                errs.push(format!("{e} appears more than once in {role}"));
            }
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) }
}

/// The Mohawer engine: the project's when set, else the global one when set,
/// else claude. Configuration only; no sign-in check.
pub fn resolve_mohawer(global: &EngineRoles, project: Option<&OrchestratorSettings>) -> String {
    [project.map(|p| p.mohawer.as_str()).unwrap_or(""), global.mohawer.as_str()]
        .into_iter()
        .find(|e| !e.is_empty())
        .unwrap_or("claude")
        .to_string()
}

/// Bahes (research) and Naqed (critic) for a generation, from the build roles
/// already resolved. Each is the project's layer, else the global one, else
/// its default (Bahes: the Orchestrator; Naqed: the Munazir); a layer counts
/// only when it names a signed-in engine. A default that is not signed in
/// falls back to the first signed-in engine (for Naqed, one other than Bahes,
/// else Bahes). `Err` when there is none.
pub fn resolve_bahes_naqed(
    global: &EngineRoles,
    project: &OrchestratorSettings,
    signed_in: &[String],
    orchestrator: &str,
    munazir: &str,
) -> Result<(String, String), String> {
    let usable: Vec<&String> = signed_in.iter().filter(|e| crate::roles::KNOWN_ENGINES.contains(&e.as_str())).collect();
    let ok = |e: &str| usable.iter().any(|u| u.as_str() == e);
    let layer = |p: &str, g: &str| [p, g].into_iter().find(|e| ok(e)).map(str::to_string);
    let first = usable.first().map(|e| e.to_string()).ok_or_else(|| "Bahes needs a signed-in engine.".to_string())?;
    let bahes = layer(&project.bahes, &global.bahes)
        .unwrap_or_else(|| if ok(orchestrator) { orchestrator.to_string() } else { first });
    let naqed = layer(&project.naqed, &global.naqed).unwrap_or_else(|| {
        if ok(munazir) {
            munazir.to_string()
        } else {
            usable.iter().find(|e| e.as_str() != bahes).map(|e| e.to_string()).unwrap_or_else(|| bahes.clone())
        }
    });
    Ok((bahes, naqed))
}

/// What Settings shows where a stored `gemini` was dropped on load.
pub const GEMINI_GONE: &str = "Gemini CLI is no longer supported; this role uses the default.";

fn clear(e: &mut String) -> bool {
    let was = e == "gemini";
    if was {
        e.clear();
    }
    was
}

fn clear_list(l: &mut Vec<String>) -> bool {
    let before = l.len();
    l.retain(|e| e != "gemini");
    l.len() != before
}

/// Clear every `gemini` in `r` (a single role becomes empty, a list loses it).
/// `true` when anything was cleared. Gemini CLI is no longer an engine.
pub fn drop_gemini(r: &mut EngineRoles) -> bool {
    let mut any = false;
    for e in [&mut r.orchestrator, &mut r.munazir, &mut r.mohawer, &mut r.bahes, &mut r.naqed] {
        any |= clear(e);
    }
    any |= clear_list(&mut r.implementers);
    any |= clear_list(&mut r.reviewers);
    any
}

/// `drop_gemini` for a component's `[orchestrator]`.
pub fn drop_gemini_settings(o: &mut OrchestratorSettings) -> bool {
    let mut any = false;
    for e in [&mut o.engine, &mut o.munazir, &mut o.mohawer, &mut o.bahes, &mut o.naqed] {
        any |= clear(e);
    }
    any |= clear_list(&mut o.implementers);
    any |= clear_list(&mut o.reviewers);
    any
}

/// Load the global roles from app_state, or all-empty if never set. A stored
/// `gemini` reads as unset; the store is not rewritten until Settings saves.
pub fn load(conn: &rusqlite::Connection) -> Result<EngineRoles, String> {
    load_noted(conn).map(|(r, _)| r)
}

/// `load`, and whether a stored `gemini` was dropped.
pub fn load_noted(conn: &rusqlite::Connection) -> Result<(EngineRoles, bool), String> {
    match db::get_app_state(conn, ENGINE_ROLES_KEY)? {
        Some(json) => {
            let mut r: EngineRoles = serde_json::from_str(&json).map_err(|e| format!("corrupt engine_roles: {e}"))?;
            let dropped = drop_gemini(&mut r);
            Ok((r, dropped))
        }
        None => Ok((EngineRoles::default(), false)),
    }
}

/// Validate then persist the global roles as JSON in app_state.
pub fn save(conn: &rusqlite::Connection, r: &EngineRoles) -> Result<(), String> {
    validate(r)?;
    let json = serde_json::to_string(r).map_err(|e| e.to_string())?;
    db::set_app_state(conn, ENGINE_ROLES_KEY, &json)
}

/// The configured layers of a list role, project first: `(layer, list)` for
/// each one that is set.
fn layers<'a>(project: &'a [String], global: &'a [String]) -> Vec<(&'static str, &'a [String])> {
    [("project", project), ("global", global)].into_iter().filter(|(_, l)| !l.is_empty()).collect()
}

/// The Orchestrator and the Munazir alone, picked as `resolve_with_notes`
/// picks them (project, then global, then default). With no engine
/// authenticated both are empty.
fn pick_orchestrator_munazir(
    global: &EngineRoles,
    project: &OrchestratorSettings,
    authenticated: &[String],
) -> (String, String) {
    let signed_in = |e: &str| authenticated.iter().any(|a| a == e);
    let one = |p: &str, g: &str| [p, g].into_iter().find(|e| signed_in(e)).map(str::to_string);
    let orchestrator = one(&project.engine, &global.orchestrator)
        .unwrap_or_else(|| authenticated.first().cloned().unwrap_or_default());
    let munazir = one(&project.munazir, &global.munazir).unwrap_or_else(|| {
        authenticated.iter().find(|e| **e != orchestrator).cloned().unwrap_or_else(|| orchestrator.clone())
    });
    (orchestrator, munazir)
}

/// Only the Orchestrator and the Munazir, for the brief and Trello intake,
/// which need no implementer: unlike `resolve_with_notes` it never fails for
/// lack of one. The lists are empty. With no engine authenticated both
/// engines are empty.
pub fn resolve_orchestrator_munazir(
    global: &EngineRoles,
    project: &OrchestratorSettings,
    authenticated: &[String],
) -> Roles {
    let (orchestrator, munazir) = pick_orchestrator_munazir(global, project, authenticated);
    Roles { orchestrator, munazir, implementers: Vec::new(), reviewers: Vec::new() }
}

/// Resolve the roles once at Start over the `authenticated` engines (in the
/// order the session lists them). Each role falls back project → global →
/// default, and a layer counts only when it holds a signed-in engine:
/// - Orchestrator: the project's if signed in, else the global one if signed
///   in, else the first authenticated engine;
/// - Munazir: likewise, else the first authenticated engine other than the
///   Orchestrator, else the Orchestrator;
/// - implementers: the first configured layer with a signed-in engine; with
///   no layer configured, every authenticated engine;
/// - reviewers: the first configured layer with a signed-in engine, else
///   every authenticated engine.
///
/// Lists keep `authenticated`'s order. No implementer left is `Err` (a Start
/// error, never a silent switch to every engine), naming each layer tried.
/// The `Vec` holds Start info lines: a configured layer that was passed over.
pub fn resolve_with_notes(
    global: &EngineRoles,
    project: &OrchestratorSettings,
    authenticated: &[String],
) -> Result<(Roles, Vec<String>), String> {
    let mut notes = Vec::new();
    let (orchestrator, munazir) = pick_orchestrator_munazir(global, project, authenticated);
    let within = |list: &[String]| -> Vec<String> { authenticated.iter().filter(|e| list.contains(e)).cloned().collect() };
    let label = |layer: &str, role: &str, list: &[String]| format!("{layer} {role} = [{}]", list.join(", "));

    let implementer_layers = layers(&project.implementers, &global.implementers);
    let implementers = match implementer_layers.iter().find(|(_, l)| !within(l).is_empty()) {
        Some((_, list)) => within(list),
        None => match implementer_layers.as_slice() {
            [] => authenticated.to_vec(),
            [(_, [only])] => {
                return Err(format!(
                    "No implementer engine is available: Implementers = [{only}] but {only} is not signed in or not enabled"
                ))
            }
            [(_, list)] => {
                return Err(format!(
                    "No implementer engine is available: Implementers = [{}] but none of them is signed in and enabled",
                    list.join(", ")
                ))
            }
            tried => {
                let named: Vec<String> = tried.iter().map(|(layer, l)| label(layer, "Implementers", l)).collect();
                return Err(format!(
                    "No implementer engine is available: {} but none of them is signed in and enabled",
                    named.join(" and ")
                ));
            }
        },
    };
    if implementers.is_empty() {
        return Err("No implementer engine is available: no engine is signed in".to_string());
    }

    let reviewer_layers = layers(&project.reviewers, &global.reviewers);
    let used = reviewer_layers.iter().position(|(_, l)| !within(l).is_empty());
    let skipped = &reviewer_layers[..used.unwrap_or(reviewer_layers.len())];
    let reviewers = match used {
        Some(i) => within(reviewer_layers[i].1),
        None => authenticated.to_vec(),
    };
    if !skipped.is_empty() {
        let named: Vec<String> = skipped.iter().map(|(layer, l)| label(layer, "Reviewers", l)).collect();
        let then = match used {
            Some(i) => format!("the {} list is used ({})", reviewer_layers[i].0, reviewers.join(", ")),
            None => format!("every signed-in engine reviews ({})", reviewers.join(", ")),
        };
        notes.push(format!("{} but none of them is signed in and enabled: {then}", named.join(" and ")));
    }
    Ok((Roles { orchestrator, munazir, implementers, reviewers }, notes))
}

/// `resolve_with_notes` without its info lines. Start uses
/// `resolve_with_notes`, so the roles alone serve the tests.
#[cfg(test)]
pub fn resolve(global: &EngineRoles, project: &OrchestratorSettings, authenticated: &[String]) -> Result<Roles, String> {
    resolve_with_notes(global, project, authenticated).map(|(roles, _)| roles)
}

/// The engines a run (or the brief) may use, in `KNOWN_ENGINES` order: every
/// engine a role names in the global roles or in any of `overrides` (the
/// `[orchestrator]` of each component root read). A role left empty in the
/// global roles and in some override falls to its default, which may pick
/// any engine, so it names every known engine. Unknown names are dropped.
/// `[engines] enabled` plays no part (spec §5).
pub fn role_engines(global: &EngineRoles, overrides: &[OrchestratorSettings]) -> Vec<&'static str> {
    // Each role as (global value, one value per override), single roles as one-item lists.
    let one = |e: &String| if e.is_empty() { Vec::new() } else { vec![e.clone()] };
    let roles: [(Vec<String>, Vec<Vec<String>>); 4] = [
        (one(&global.orchestrator), overrides.iter().map(|o| one(&o.engine)).collect()),
        (one(&global.munazir), overrides.iter().map(|o| one(&o.munazir)).collect()),
        (global.implementers.clone(), overrides.iter().map(|o| o.implementers.clone()).collect()),
        (global.reviewers.clone(), overrides.iter().map(|o| o.reviewers.clone()).collect()),
    ];
    let mut named: Vec<String> = Vec::new();
    for (g, per_root) in roles {
        let unset = g.is_empty() && (per_root.is_empty() || per_root.iter().any(Vec::is_empty));
        if unset {
            return crate::roles::KNOWN_ENGINES.to_vec();
        }
        named.extend(g);
        named.extend(per_root.into_iter().flatten());
    }
    crate::roles::KNOWN_ENGINES.iter().copied().filter(|e| named.iter().any(|n| n == e)).collect()
}

/// Start's roles with Antigravity's fence (ruling R28).
#[derive(Debug)]
pub struct StartRoles {
    /// The signed-in engines the run uses: without `agy` when it was left out.
    pub engines: Vec<String>,
    /// `resolve_with_notes` over [`StartRoles::engines`].
    pub resolved: Result<(Roles, Vec<String>), String>,
    /// The lines that refuse Start: the fence failed and `agy` holds a role the user set, or
    /// no other engine can take its place.
    pub blocking: Vec<String>,
    /// The warning when `agy` was left out of the default pools.
    pub left_out: Option<String>,
}

/// The roles `engine` was given by a configured layer (project, then global) rather than as a
/// default fill, as `resolve_with_notes` picks them over `signed_in`: the Orchestrator or the
/// Munazir from the first layer naming a signed-in engine, the Implementers or Reviewers from
/// the first layer holding one.
fn set_by_user(global: &EngineRoles, project: &OrchestratorSettings, signed_in: &[String], engine: &str) -> bool {
    let ok = |e: &str| signed_in.iter().any(|s| s == e);
    let one = |p: &str, g: &str| [p, g].into_iter().find(|e| ok(e)) == Some(engine);
    let list = |p: &[String], g: &[String]| {
        layers(p, g).into_iter().find(|(_, l)| l.iter().any(|e| ok(e))).is_some_and(|(_, l)| l.iter().any(|e| e == engine))
    };
    one(&project.engine, &global.orchestrator)
        || one(&project.munazir, &global.munazir)
        || list(&project.implementers, &global.implementers)
        || list(&project.reviewers, &global.reviewers)
}

/// Start's roles (ruling R28). `resolve_with_notes` over `signed_in`; when `agy` holds a role
/// there, `fence` is asked (the self-test may run in it: it is asked at most once and only
/// then). A failed fence leaves `agy` out as if it were signed out, with a warning, when it
/// only fills default pools and every role still has an engine without it; else the fence's
/// line refuses Start and the roles stay as resolved.
pub fn resolve_for_start(
    global: &EngineRoles,
    project: &OrchestratorSettings,
    signed_in: &[String],
    fence: &mut dyn FnMut() -> Result<(), String>,
) -> StartRoles {
    let with = resolve_with_notes(global, project, signed_in);
    let keep = |resolved| StartRoles { engines: signed_in.to_vec(), resolved, blocking: Vec::new(), left_out: None };
    let holds = |r: &Roles| {
        [&r.orchestrator, &r.munazir].into_iter().chain(&r.implementers).chain(&r.reviewers).any(|e| e == "agy")
    };
    let Ok((roles, _)) = &with else { return keep(with) };
    if !holds(roles) {
        return keep(with);
    }
    let Err(why) = fence() else { return keep(with) };
    let without: Vec<String> = signed_in.iter().filter(|e| *e != "agy").cloned().collect();
    let dropped = resolve_with_notes(global, project, &without);
    let leaves_a_gap = match &dropped {
        Ok((r, _)) => r.orchestrator.is_empty() || r.munazir.is_empty() || r.implementers.is_empty() || r.reviewers.is_empty(),
        Err(_) => true,
    };
    if set_by_user(global, project, signed_in, "agy") || leaves_a_gap {
        let blocking = crate::preflight::agy_fence_lines(roles, &Err(why));
        return StartRoles { blocking, ..keep(with) };
    }
    StartRoles { engines: without, resolved: dropped, blocking: Vec::new(), left_out: Some(crate::preflight::agy_left_out_line(&why)) }
}

/// The one Start line naming the session's roles, e.g. `Roles: Orchestrator
/// codex · Munazir claude · Implementers claude · Reviewers codex`.
pub fn summary(roles: &Roles) -> String {
    format!(
        "Roles: Orchestrator {} · Munazir {} · Implementers {} · Reviewers {}",
        roles.orchestrator,
        roles.munazir,
        roles.implementers.join(", "),
        roles.reviewers.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    fn global(o: &str, m: &str, i: &[&str], r: &[&str]) -> EngineRoles {
        EngineRoles { orchestrator: o.into(), munazir: m.into(), mohawer: String::new(), bahes: String::new(), naqed: String::new(), implementers: v(i), reviewers: v(r) }
    }

    fn project(o: &str, m: &str, i: &[&str], r: &[&str]) -> OrchestratorSettings {
        OrchestratorSettings { engine: o.into(), munazir: m.into(), implementers: v(i), reviewers: v(r), ..Default::default() }
    }

    fn roles(o: &str, m: &str, i: &[&str], r: &[&str]) -> Roles {
        Roles { orchestrator: o.into(), munazir: m.into(), implementers: v(i), reviewers: v(r) }
    }

    #[test]
    fn resolve_orchestrator_munazir_needs_no_implementer() {
        let auth = v(&["agy", "claude"]);
        let g = global("", "", &["codex"], &[]); // implementers unusable: resolve() would Err
        assert!(resolve(&g, &OrchestratorSettings::default(), &v(&["agy"])).is_err());
        let r = resolve_orchestrator_munazir(&g, &OrchestratorSettings::default(), &auth);
        assert_eq!((r.orchestrator.as_str(), r.munazir.as_str()), ("agy", "claude"));
        assert!(r.implementers.is_empty() && r.reviewers.is_empty());
        let r = resolve_orchestrator_munazir(&g, &OrchestratorSettings::default(), &[]);
        assert!(r.orchestrator.is_empty());
    }

    const FENCE_FAILED: &str =
        "refusing to run agy: Antigravity 1.5.27 failed Mezkaa's safety check: worker run: it reached the network";

    /// A fence answer that counts how often it was asked.
    fn fence_of<'a>(answer: Result<(), &'a str>, asked: &'a std::cell::Cell<usize>) -> impl FnMut() -> Result<(), String> + 'a {
        move || {
            asked.set(asked.get() + 1);
            answer.map_err(str::to_string)
        }
    }

    #[test]
    fn fence_failure_drops_agy_from_default_pools() {
        let auth = v(&["claude", "codex", "agy"]);
        let asked = std::cell::Cell::new(0);
        // Nothing set: agy only fills the default pools, so it sits out, as a signed-out engine would.
        let s = resolve_for_start(&EngineRoles::default(), &OrchestratorSettings::default(), &auth, &mut fence_of(Err(FENCE_FAILED), &asked));
        assert_eq!(asked.get(), 1);
        assert_eq!(s.engines, v(&["claude", "codex"]));
        let (r, _) = s.resolved.clone().unwrap();
        assert_eq!(r, roles("claude", "codex", &["claude", "codex"], &["claude", "codex"]));
        assert!(s.blocking.is_empty(), "{:?}", s.blocking);
        assert_eq!(
            s.left_out.as_deref(),
            Some("Antigravity was left out of this run: Antigravity 1.5.27 failed Mezkaa's safety check: worker run: it reached the network. Check again under Settings → General → Antigravity to use it.")
        );
        // A Munazir filled by default (the first engine other than the Orchestrator) is a pool too.
        let s = resolve_for_start(&EngineRoles::default(), &OrchestratorSettings::default(), &v(&["claude", "agy"]), &mut fence_of(Err(FENCE_FAILED), &asked));
        assert_eq!(s.resolved.unwrap().0, roles("claude", "claude", &["claude"], &["claude"]));
        assert!(s.blocking.is_empty() && s.left_out.is_some());
        // A configured layer that agy is not in is no reason to block either.
        let g = global("codex", "claude", &[], &[]);
        let s = resolve_for_start(&g, &OrchestratorSettings::default(), &auth, &mut fence_of(Err(FENCE_FAILED), &asked));
        assert_eq!(s.resolved.unwrap().0, roles("codex", "claude", &["claude", "codex"], &["claude", "codex"]));
        assert!(s.blocking.is_empty());
        // A passed fence keeps agy everywhere and says nothing.
        let s = resolve_for_start(&EngineRoles::default(), &OrchestratorSettings::default(), &auth, &mut fence_of(Ok(()), &asked));
        assert_eq!(s.engines, auth);
        assert_eq!(s.resolved.unwrap().0.implementers, auth);
        assert!(s.blocking.is_empty() && s.left_out.is_none());
        // No role on agy: the fence is not even asked (no self-test for an engine that takes no part).
        let before = asked.get();
        let s = resolve_for_start(&global("claude", "codex", &["claude"], &["codex"]), &OrchestratorSettings::default(), &auth, &mut fence_of(Err(FENCE_FAILED), &asked));
        assert_eq!(asked.get(), before);
        assert_eq!(s.engines, auth);
        assert!(s.blocking.is_empty() && s.left_out.is_none());
    }

    #[test]
    fn fence_failure_blocks_an_explicit_agy_role() {
        let auth = v(&["claude", "codex", "agy"]);
        let asked = std::cell::Cell::new(0);
        let none = OrchestratorSettings::default();
        for (g, p, held) in [
            (global("agy", "", &[], &[]), none.clone(), "the Orchestrator"),
            (global("", "", &[], &[]), project("", "agy", &[], &[]), "the Munazir"),
            (global("", "", &["agy", "claude"], &[]), none.clone(), "an Implementer"),
            (global("", "", &[], &["codex"]), project("", "", &[], &["agy"]), "a Reviewer"),
        ] {
            let s = resolve_for_start(&g, &p, &auth, &mut fence_of(Err(FENCE_FAILED), &asked));
            assert_eq!(s.engines, auth, "{held}: the run keeps its engines (it is refused)");
            assert!(s.left_out.is_none(), "{held}");
            assert_eq!(s.blocking.len(), 1, "{held}");
            assert!(s.blocking[0].starts_with("Antigravity cannot be "), "{held}: {:?}", s.blocking);
            assert!(s.blocking[0].contains(held), "{held}: {:?}", s.blocking);
            assert!(s.blocking[0].contains("failed Mezkaa's safety check"), "{:?}", s.blocking);
        }
        // A configured layer that holds agy but is passed over (agy is in a later layer only) is
        // the layer used: the project's Implementers win over the global ones.
        let s = resolve_for_start(&global("", "", &["agy"], &[]), &project("", "", &["claude"], &[]), &auth, &mut fence_of(Err(FENCE_FAILED), &asked));
        assert!(s.blocking.is_empty(), "the global Implementers are not used: {:?}", s.blocking);
        assert_eq!(s.engines, v(&["claude", "codex"]));
    }

    #[test]
    fn fence_failure_blocks_when_no_other_engine() {
        let asked = std::cell::Cell::new(0);
        // Antigravity is the only signed-in engine: dropping it leaves every role empty.
        let s = resolve_for_start(&EngineRoles::default(), &OrchestratorSettings::default(), &v(&["agy"]), &mut fence_of(Err(FENCE_FAILED), &asked));
        assert_eq!(s.engines, v(&["agy"]));
        assert!(s.left_out.is_none());
        assert_eq!(s.blocking.len(), 1, "{:?}", s.blocking);
        assert!(s.blocking[0].starts_with("Antigravity cannot be the Orchestrator, the Munazir, an Implementer or a Reviewer: "), "{:?}", s.blocking);
        // Reviewers configured on an engine that is not signed in fall to the pool, which is
        // agy alone: still no other engine.
        let s = resolve_for_start(&global("", "", &[], &["codex"]), &OrchestratorSettings::default(), &v(&["agy"]), &mut fence_of(Err(FENCE_FAILED), &asked));
        assert_eq!(s.blocking.len(), 1, "{:?}", s.blocking);
        assert!(s.left_out.is_none());
        // A not-yet-run check that fails blocks the same way.
        let never = "refusing to run agy: Antigravity's safety check has not run yet";
        let s = resolve_for_start(&EngineRoles::default(), &OrchestratorSettings::default(), &v(&["agy"]), &mut fence_of(Err(never), &asked));
        assert!(s.blocking[0].contains("Antigravity's safety check has not run yet"), "{:?}", s.blocking);
    }

    #[test]
    fn resolve_uses_project_then_global_then_default() {
        let auth = v(&["claude", "codex", "agy"]);
        // Nothing set anywhere: the defaults (today's behaviour).
        let r = resolve(&EngineRoles::default(), &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(r, roles("claude", "codex", &["claude", "codex", "agy"], &["claude", "codex", "agy"]));
        // Global only.
        let g = global("codex", "claude", &["claude"], &["codex"]);
        let r = resolve(&g, &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(r, roles("codex", "claude", &["claude"], &["codex"]));
        // The project overrides any role; an empty project field inherits.
        let r = resolve(&g, &project("agy", "", &["codex"], &[]), &auth).unwrap();
        assert_eq!(r, roles("agy", "claude", &["codex"], &["codex"]));
        let r = resolve(&g, &project("", "codex", &[], &["claude", "agy"]), &auth).unwrap();
        assert_eq!(r, roles("codex", "codex", &["claude"], &["claude", "agy"]));
    }

    #[test]
    fn resolve_keeps_the_pick_roles_defaults_and_fallbacks() {
        // The coverage `orchestrator::pick_roles` had, on the resolver.
        let auth = v(&["claude", "codex"]);
        let none = EngineRoles::default();
        let pair = |r: Roles| (r.orchestrator, r.munazir);
        let r = resolve(&none, &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(pair(r), ("claude".into(), "codex".into()));
        let r = resolve(&none, &project("codex", "", &[], &[]), &auth).unwrap();
        assert_eq!(pair(r), ("codex".into(), "claude".into()));
        // A configured engine that is not authenticated falls back to the default.
        let r = resolve(&none, &project("", "agy", &[], &[]), &auth).unwrap();
        assert_eq!(pair(r), ("claude".into(), "codex".into()));
        let r = resolve(&global("agy", "", &[], &[]), &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(pair(r), ("claude".into(), "codex".into()));
        // A single engine: the Munazir is the Orchestrator.
        let r = resolve(&none, &OrchestratorSettings::default(), &v(&["codex"])).unwrap();
        assert_eq!(pair(r), ("codex".into(), "codex".into()));
    }

    #[test]
    fn resolve_intersects_with_authenticated_and_keeps_enabled_order() {
        let auth = v(&["claude", "codex"]);
        let g = global("", "", &["codex", "claude"], &["agy", "codex", "claude"]);
        let r = resolve(&g, &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(r.implementers, v(&["claude", "codex"]), "authenticated order, not the configured one");
        assert_eq!(r.reviewers, v(&["claude", "codex"]), "agy is not signed in");
        // Reviewers that are all unavailable fall back to every engine, with a note.
        let g = global("", "", &[], &["agy"]);
        let r = resolve(&g, &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(r.reviewers, auth);
        let (_, n) = resolve_with_notes(&g, &OrchestratorSettings::default(), &auth).unwrap();
        assert_eq!(n.len(), 1);
        assert!(n[0].contains("Reviewers = [agy]") && n[0].contains("claude, codex"), "{n:?}");
        let (_, n) = resolve_with_notes(&EngineRoles::default(), &OrchestratorSettings::default(), &auth).unwrap();
        assert!(n.is_empty());
    }

    #[test]
    fn resolve_errors_when_no_implementer_is_available() {
        // `resolve` returns a `Result`: Err is the Start error.
        let err = resolve(&global("", "", &["claude"], &[]), &OrchestratorSettings::default(), &v(&["codex", "agy"]))
            .unwrap_err();
        assert_eq!(err, "No implementer engine is available: Implementers = [claude] but claude is not signed in or not enabled");
        let err = resolve(&EngineRoles::default(), &project("", "", &["claude", "codex"], &[]), &v(&["agy"])).unwrap_err();
        assert!(err.contains("Implementers = [claude, codex]"), "{err}");
        // No roles set and nothing signed in.
        let err = resolve(&EngineRoles::default(), &OrchestratorSettings::default(), &[]).unwrap_err();
        assert!(err.starts_with("No implementer engine is available"), "{err}");
    }

    #[test]
    fn orchestrator_and_munazir_fall_back_project_then_global_then_default() {
        let auth = v(&["claude", "codex"]);
        // The project's agy is not signed in: the global codex, not the default claude.
        let r = resolve(&global("codex", "", &[], &[]), &project("agy", "", &[], &[]), &auth).unwrap();
        assert_eq!(r.orchestrator, "codex");
        assert_eq!(r.munazir, "claude");
        let r = resolve(&global("", "codex", &[], &[]), &project("", "agy", &[], &[]), &auth).unwrap();
        assert_eq!(r.munazir, "codex", "the global Munazir, not the default");
        // Neither layer signed in: the default.
        let r = resolve(&global("agy", "agy", &[], &[]), &project("agy", "agy", &[], &[]), &auth).unwrap();
        assert_eq!((r.orchestrator.as_str(), r.munazir.as_str()), ("claude", "codex"));
    }

    #[test]
    fn reviewers_fall_back_project_then_global_then_all() {
        let auth = v(&["claude", "codex"]);
        let g = global("", "", &[], &["codex"]);
        let p = project("", "", &[], &["agy"]);
        let (r, notes) = resolve_with_notes(&g, &p, &auth).unwrap();
        assert_eq!(r.reviewers, v(&["codex"]), "the global list, not every engine");
        assert!(notes.iter().any(|n| n.contains("project Reviewers = [agy]")), "{notes:?}");
        // Both layers unavailable: every signed-in engine, with the info line.
        let (r, notes) = resolve_with_notes(&global("", "", &[], &["agy"]), &p, &auth).unwrap();
        assert_eq!(r.reviewers, auth);
        assert!(notes.iter().any(|n| n.contains("every signed-in engine reviews")), "{notes:?}");
    }

    #[test]
    fn implementers_fall_back_project_then_global_and_never_to_all() {
        let auth = v(&["claude", "codex"]);
        let r = resolve(&global("", "", &["claude"], &[]), &project("", "", &["agy"], &[]), &auth).unwrap();
        assert_eq!(r.implementers, v(&["claude"]), "the global list");
        // Both configured layers unavailable: Err naming both, never every engine.
        let err = resolve(&global("", "", &["codex"], &[]), &project("", "", &["agy"], &[]), &v(&["claude"])).unwrap_err();
        assert!(err.contains("project Implementers = [agy]") && err.contains("global Implementers = [codex]"), "{err}");
    }

    #[test]
    fn stored_gemini_roles_fall_back_and_note() {
        let mut r = EngineRoles { orchestrator: "gemini".into(), implementers: v(&["gemini", "codex"]), ..Default::default() };
        assert!(drop_gemini(&mut r));
        assert_eq!(r.orchestrator, "");
        assert_eq!(r.implementers, v(&["codex"]));
        assert!(!drop_gemini(&mut r), "nothing left to drop");
        let mut o = project("claude", "gemini", &["gemini"], &["codex", "gemini"]);
        o.bahes = "gemini".into();
        assert!(drop_gemini_settings(&mut o));
        assert_eq!((o.engine.as_str(), o.munazir.as_str(), o.bahes.as_str()), ("claude", "", ""));
        assert!(o.implementers.is_empty());
        assert_eq!(o.reviewers, v(&["codex"]));
        assert!(!drop_gemini_settings(&mut o));
        assert!(GEMINI_GONE.starts_with("Gemini CLI is no longer supported"));
    }

    #[test]
    fn load_drops_a_stored_gemini_and_says_so() {
        let c = mem();
        db::set_app_state(&c, ENGINE_ROLES_KEY, r#"{"orchestrator":"gemini","reviewers":["gemini","claude"]}"#).unwrap();
        let (r, dropped) = load_noted(&c).unwrap();
        assert!(dropped);
        assert_eq!((r.orchestrator.as_str(), r.reviewers.clone()), ("", v(&["claude"])));
        assert_eq!(load(&c).unwrap(), r);
        assert!(!load_noted(&mem()).unwrap().1);
    }

    #[test]
    fn resolve_puts_agy_in_every_default_pool() {
        let auth = v(&["claude", "codex", "agy"]);
        let r = resolve(&EngineRoles::default(), &OrchestratorSettings::default(), &auth).unwrap();
        assert!(r.implementers.contains(&"agy".to_string()) && r.reviewers.contains(&"agy".to_string()));
    }

    fn mem() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        c
    }

    #[test]
    fn set_engine_roles_rejects_unknown_engines_and_duplicates() {
        let c = mem();
        assert_eq!(load(&c).unwrap(), EngineRoles::default(), "unset is all-empty");
        let target = global("codex", "claude", &["claude"], &["codex"]);
        save(&c, &target).unwrap();
        assert_eq!(load(&c).unwrap(), target);
        for (bad, needle) in [
            (global("bard", "", &[], &[]), "bard"),
            (global("", "bard", &[], &[]), "bard"),
            (global("", "", &["bard"], &[]), "bard"),
            (global("", "", &[], &["bard"]), "bard"),
            (global("", "", &["claude", "claude"], &[]), "more than once"),
            (global("", "", &[], &["codex", "codex"]), "more than once"),
        ] {
            let err = save(&c, &bad).unwrap_err();
            assert!(err.contains(needle), "{bad:?}: {err}");
        }
        assert_eq!(load(&c).unwrap(), target, "a rejected save persists nothing");
        // Antigravity may implement, review, orchestrate and argue.
        assert!(validate(&global("agy", "agy", &["agy"], &["agy"])).is_ok());
    }

    #[test]
    fn role_engines_are_the_engines_the_roles_name() {
        let none = OrchestratorSettings::default();
        // Every role set globally: only the named engines.
        let g = global("codex", "claude", &["claude"], &["codex"]);
        assert_eq!(role_engines(&g, &[none.clone()]), vec!["claude", "codex"]);
        assert_eq!(role_engines(&g, &[]), vec!["claude", "codex"], "no root read: the global roles alone");
        // A project override adds its engines (the resolver may fall back to the global layer).
        let p = project("agy", "", &[], &[]);
        assert_eq!(role_engines(&g, &[p]), vec!["claude", "codex", "agy"]);
        // A role empty globally and in a root falls to its default: any engine.
        let g2 = global("codex", "claude", &["claude"], &[]);
        assert_eq!(role_engines(&g2, &[none.clone()]), crate::roles::KNOWN_ENGINES.to_vec());
        // ...unless every root read sets it.
        assert_eq!(role_engines(&g2, &[project("", "", &[], &["codex"])]), vec!["claude", "codex"]);
        assert_eq!(
            role_engines(&g2, &[project("", "", &[], &["codex"]), none]),
            crate::roles::KNOWN_ENGINES.to_vec(),
            "a second root leaves Reviewers unset"
        );
        // Nothing set anywhere: every known engine, as before roles existed.
        assert_eq!(role_engines(&EngineRoles::default(), &[]), crate::roles::KNOWN_ENGINES.to_vec());
        // An unknown name (a hand-edited config.toml) is dropped.
        assert_eq!(role_engines(&global("codex", "codex", &["bard"], &["codex"]), &[]), vec!["codex"]);
    }

    #[test]
    fn resolve_mohawer_project_then_global_then_claude() {
        let g = |m: &str| EngineRoles { mohawer: m.into(), ..Default::default() };
        let p = |m: &str| OrchestratorSettings { mohawer: m.into(), ..Default::default() };
        assert_eq!(resolve_mohawer(&g("codex"), Some(&p("claude"))), "claude");
        assert_eq!(resolve_mohawer(&g("codex"), None), "codex");
        assert_eq!(resolve_mohawer(&g(""), None), "claude");
        assert_eq!(resolve_mohawer(&g(""), Some(&p(""))), "claude");
        assert_eq!(resolve_mohawer(&g("codex"), Some(&p(""))), "codex");
    }

    #[test]
    fn validate_rejects_unknown_mohawer() {
        let m = |e: &str| EngineRoles { mohawer: e.into(), ..Default::default() };
        assert!(validate(&m("agy")).is_ok());
        assert_eq!(validate(&m("zed")).unwrap_err(), "unknown engine 'zed' for mohawer");
        assert!(validate(&m("codex")).is_ok() && validate(&m("")).is_ok());
    }

    #[test]
    fn role_engines_ignores_mohawer() {
        let g = EngineRoles { mohawer: "codex".into(), ..global("claude", "claude", &["claude"], &["claude"]) };
        assert_eq!(role_engines(&g, &[]), vec!["claude"]);
    }

    #[test]
    fn old_roles_json_loads_with_empty_mohawer() {
        let r: EngineRoles =
            serde_json::from_str(r#"{"orchestrator":"codex","munazir":"claude","implementers":["claude"],"reviewers":[]}"#).unwrap();
        assert_eq!(r.mohawer, "");
        assert_eq!(r.orchestrator, "codex");
    }

    #[test]
    fn summary_names_every_role() {
        assert_eq!(
            summary(&roles("codex", "claude", &["claude"], &["codex"])),
            "Roles: Orchestrator codex · Munazir claude · Implementers claude · Reviewers codex"
        );
    }

    fn bn(g: (&str, &str), p: (&str, &str), signed: &[&str], o: &str, m: &str) -> Result<(String, String), String> {
        let gl = EngineRoles { bahes: g.0.into(), naqed: g.1.into(), ..Default::default() };
        let pr = OrchestratorSettings { bahes: p.0.into(), naqed: p.1.into(), ..Default::default() };
        resolve_bahes_naqed(&gl, &pr, &v(signed), o, m)
    }
    fn pair(a: &str, b: &str) -> Result<(String, String), String> {
        Ok((a.to_string(), b.to_string()))
    }

    #[test]
    fn bahes_naqed_empty_follow_orchestrator_and_munazir() {
        assert_eq!(bn(("", ""), ("", ""), &["codex", "claude"], "codex", "claude"), pair("codex", "claude"));
    }

    #[test]
    fn bahes_naqed_project_beats_global_beats_default() {
        let r = bn(("claude", "codex"), ("codex", ""), &["claude", "codex"], "claude", "claude");
        assert_eq!(r, pair("codex", "codex"));
    }

    #[test]
    fn a_layer_naming_a_signed_out_engine_is_skipped() {
        let r = bn(("codex", ""), ("", ""), &["claude"], "claude", "claude");
        assert_eq!(r, pair("claude", "claude"));
    }

    #[test]
    fn one_engine_signed_in_naqed_is_bahes() {
        assert_eq!(bn(("", ""), ("", ""), &["claude"], "claude", "agy"), pair("claude", "claude"));
    }

    #[test]
    fn an_agy_orchestrator_drives_bahes_directly() {
        assert_eq!(bn(("", ""), ("", ""), &["agy", "claude"], "agy", "claude"), pair("agy", "claude"));
    }

    #[test]
    fn no_engine_signed_in_is_err() {
        assert_eq!(
            bn(("", ""), ("", ""), &[], "", ""),
            Err("Bahes needs a signed-in engine.".to_string())
        );
    }

    #[test]
    fn validate_takes_agy_as_bahes_or_naqed() {
        let b = |e: &str| EngineRoles { bahes: e.into(), ..Default::default() };
        let n = |e: &str| EngineRoles { naqed: e.into(), ..Default::default() };
        assert!(validate(&b("agy")).is_ok() && validate(&n("agy")).is_ok());
        assert!(validate(&b("zed")).unwrap_err().contains("unknown engine 'zed' for bahes"));
        for e in ["", "claude", "codex", "agy"] {
            assert!(validate(&b(e)).is_ok());
            assert!(validate(&n(e)).is_ok());
        }
    }
}
