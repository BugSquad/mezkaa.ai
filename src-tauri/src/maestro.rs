//! UiDriver for Android via the `maestro` CLI: thin, injectable wrappers so the
//! flow-execution logic is unit-testable without Maestro or a device. Mirrors
//! `android.rs`.

use std::path::{Component, Path, PathBuf};

/// `maestro test [-e k=v]... <flow>`. Maestro auto-discovers the connected device.
/// Each `params` pair becomes one `-e k=v` before the flow path, in order — this is
/// how a credential value resolved from the keychain reaches Maestro without ever
/// being written into the flow file itself.
pub fn maestro_test_argv(flow_abs: &str, params: &[(String, String)]) -> Vec<String> {
    let mut v: Vec<String> = vec!["maestro".into(), "test".into()];
    for (k, val) in params {
        v.push("-e".into());
        v.push(format!("{k}={val}"));
    }
    v.push(flow_abs.into());
    v
}

/// Resolve a story's `nav_flow` against the component root. `nav_flow` is authored
/// by an agent, so it is untrusted input: an absolute path, a `..` segment, or a
/// symlink out of the tree must not turn QC into a runner for arbitrary flows.
/// Returns the canonical path, which is guaranteed to sit under the root.
pub fn resolve_flow_path(component_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(format!("nav_flow must be relative to the component root: {rel}"));
    }
    if rel_path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
        return Err(format!("nav_flow must not escape the component root: {rel}"));
    }
    let joined = component_root.join(rel_path);
    let flow = joined
        .canonicalize()
        .map_err(|_| format!("nav_flow file not found: {}", joined.display()))?;
    let root = component_root
        .canonicalize()
        .map_err(|e| format!("component root not readable: {e}"))?;
    if !flow.starts_with(&root) {
        // A symlink inside the tree pointing out of it.
        return Err(format!("nav_flow must not escape the component root: {rel}"));
    }
    Ok(flow)
}

/// Parse the `appId:` header from a Maestro flow YAML. Only the **header** is
/// scanned: a leading `---` is the YAML document start, and the next `---` ends
/// the header and begins the flow body. Strips surrounding whitespace, optional
/// quotes, and a trailing YAML comment. Errors if no header appId exists — a flow
/// with no appId cannot be validated against the runner package, so QC must not
/// run it. Body lines are ignored because flows are agent-authored (Slice 2b) and
/// a step like `inputText: "appId: ..."` must not be mistaken for the header.
pub fn read_flow_app_id(flow_src: &str) -> Result<String, String> {
    let mut started = false;
    for line in flow_src.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t == "---" {
            if started {
                break; // header is over; everything below is the flow body
            }
            started = true; // leading document separator
            continue;
        }
        started = true;
        if let Some(rest) = t.strip_prefix("appId:") {
            let v = yaml_scalar(rest.trim());
            if !v.is_empty() {
                return Ok(v.to_string());
            }
        }
    }
    Err("flow has no `appId:` header".into())
}

/// Is this flow usable? Resolve + contain it to `root`, read it, parse the header
/// `appId`, and require it to equal the configured runner `package`. The single
/// source of truth for that question: QC calls it before running a flow, and the
/// author run calls it before committing an agent-authored one, so author-time and
/// QC-time can never disagree. Every error names the flow, so callers only prefix.
pub fn validate_flow(root: &Path, rel: &str, package: &str) -> Result<PathBuf, String> {
    let flow_abs = resolve_flow_path(root, rel)?;
    let src = std::fs::read_to_string(&flow_abs)
        .map_err(|e| format!("read nav_flow {}: {e}", flow_abs.display()))?;
    let app_id = read_flow_app_id(&src).map_err(|e| format!("{e} ({rel})"))?;
    if app_id != package {
        return Err(format!(
            "flow appId '{app_id}' != configured package '{package}' ({rel})"
        ));
    }
    Ok(flow_abs)
}

/// The value of a single-line YAML scalar: a quoted string keeps its contents
/// verbatim (a `#` inside quotes is data, not a comment); an unquoted one ends at
/// the first ` #`.
fn yaml_scalar(raw: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(body) = raw.strip_prefix(q) {
            if let Some(end) = body.find(q) {
                return &body[..end];
            }
        }
    }
    match raw.find(" #").or_else(|| raw.starts_with('#').then_some(0)) {
        Some(i) => raw[..i].trim_end(),
        None => raw,
    }
}

/// Every distinct `${name}` a flow references, in first-seen order. The caller
/// resolves each name (e.g. from the keychain) and passes it as a `-e` param, so
/// a credential value never has to live in the flow file.
pub fn flow_params(flow_src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = flow_src.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if let Some(end_rel) = flow_src[i + 2..].find('}') {
                let name = flow_src[i + 2..i + 2 + end_rel].trim().to_string();
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
                i = i + 2 + end_rel + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Run one Maestro flow. `run(bin, args, cwd)` executes a command and returns Err on
/// non-zero exit (injected; real wiring uses the same `run_cmd` as the Android
/// runner). A failure — element not found, assertion timeout, crash — is mapped to a
/// typed error naming the flow, so QC ends the run loud with no screenshot. `params`
/// is passed straight through to `maestro_test_argv`: a resolved credential value
/// lives only in this process's argv, never in the flow file.
pub fn run_flow(
    flow_abs: &Path,
    cwd: &Path,
    params: &[(String, String)],
    run: &mut dyn FnMut(&str, &[String], &Path) -> Result<(), String>,
) -> Result<(), String> {
    let flow_str = flow_abs.to_string_lossy().to_string();
    let args = maestro_test_argv(&flow_str, params);
    run(&args[0], &args[1..], cwd)
        .map_err(|e| format!("maestro flow failed: {e} ({})", flow_abs.display()))
}

/// The flow-authoring contract appended to a story prompt. Authoring is blind —
/// the engine never runs Maestro — so this block is the only lever on flow
/// quality. The path and package are injected as literals: the engine is told the
/// exact strings to write, never asked to infer them.
pub fn flow_contract(rel: &str, package: &str) -> String {
    format!(
        "\n\n---\n\n\
## Required deliverable: the QC navigation flow\n\n\
Mezkaa verifies this story visually: it drives the app with Maestro to the screen \
you implement, screenshots it, and compares it to the design. You MUST author that \
navigation flow as part of this story.\n\n\
- Write it to exactly `{rel}`, relative to your current working directory. Create the \
directory if it does not exist.\n\
- Its header MUST be exactly `appId: {package}`.\n\
- It MUST end on the screen this story implements, with that screen fully rendered \
and ready to screenshot.\n\
- It MUST be valid Maestro YAML. Rely on these commands: `launchApp`, `tapOn`, \
`inputText`, `assertVisible`, `scroll`.\n\n\
Write it in exactly this shape:\n\n\
```yaml\n\
appId: {package}\n\
---\n\
- launchApp\n\
- tapOn: \"Sign in\"\n\
- inputText: \"demo@example.com\"\n\
- tapOn: \"Continue\"\n\
- assertVisible: \"Destinations\"\n\
```\n\n\
The run FAILS if this file is missing, is written anywhere else, or its `appId` is \
not `{package}`."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// A fresh scratch dir per test — the containment checks need real paths on
    /// disk because they canonicalize.
    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_flow_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn test_argv_is_maestro_test_flow() {
        assert_eq!(
            maestro_test_argv("/repo/qc/flows/login.yaml", &[]),
            vec!["maestro".to_string(), "test".into(), "/repo/qc/flows/login.yaml".into()]
        );
    }

    #[test]
    fn read_app_id_parses_header() {
        let src = "appId: com.bugsquad.lumen.debug\n---\n- launchApp\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.bugsquad.lumen.debug");
    }

    #[test]
    fn read_app_id_tolerates_quotes_and_spacing() {
        let src = "appId:    \"com.example.app\"  \n- launchApp\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.example.app");
    }

    #[test]
    fn read_app_id_errors_when_absent() {
        let src = "- launchApp\n- tapOn: Sign in\n";
        assert!(read_flow_app_id(src).is_err());
    }

    #[test]
    fn read_app_id_ignores_inline_comment() {
        let src = "appId: com.example.app # debug package\n- launchApp\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.example.app");
    }

    #[test]
    fn read_app_id_keeps_hash_inside_quotes() {
        let src = "appId: \"com.example.app#x\" # note\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.example.app#x");
    }

    #[test]
    fn read_app_id_ignores_an_app_id_line_in_the_flow_body() {
        // Slice 2b: agents generate flow bodies, so a body line that happens to
        // start `appId:` must never be mistaken for the header.
        let src = "appId: com.real.app\n---\n- launchApp\n- inputText: \"appId: com.fake.app\"\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.real.app");
    }

    #[test]
    fn read_app_id_allows_a_leading_document_separator() {
        // A leading `---` starts the YAML document; it does not end the header.
        let src = "---\nappId: com.example.app\n---\n- launchApp\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.example.app");
    }

    #[test]
    fn read_app_id_errors_when_only_the_body_has_one() {
        let src = "---\n- launchApp\n- inputText: \"appId: com.fake.app\"\n";
        assert!(read_flow_app_id(src).is_err(), "a body-only appId is not a header");
    }

    #[test]
    fn read_app_id_does_not_fall_through_to_a_bare_app_id_in_the_body() {
        // Discriminating test: the OLD whole-file scan returned "com.fake.app"
        // here. Header-only parsing must reject this flow outright — the body is
        // not a header, however well-formed the line looks.
        let src = "---\n- launchApp\n---\nappId: com.fake.app\n";
        assert!(
            read_flow_app_id(src).is_err(),
            "a bare appId below the body separator is not a header"
        );
    }

    #[test]
    fn read_app_id_survives_a_comment_before_the_document_separator() {
        // A leading comment must not be mistaken for header content — otherwise
        // the following `---` reads as the header/body boundary and the real
        // header below it is never seen.
        let src = "# Login flow\n---\nappId: com.example.app\n---\n- launchApp\n";
        assert_eq!(read_flow_app_id(src).unwrap(), "com.example.app");
    }

    #[test]
    fn resolve_flow_path_accepts_a_flow_under_the_root() {
        let root = tmpdir("ok");
        std::fs::create_dir_all(root.join("qc/flows")).unwrap();
        std::fs::write(root.join("qc/flows/login.yaml"), "appId: a\n").unwrap();
        let p = resolve_flow_path(&root, "qc/flows/login.yaml").unwrap();
        assert!(p.ends_with("qc/flows/login.yaml"), "got {}", p.display());
    }

    #[test]
    fn resolve_flow_path_rejects_absolute_and_parent_escapes() {
        let root = tmpdir("escape");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("outside.yaml"), "appId: a\n").unwrap();
        let sub = root.join("cmp");
        std::fs::create_dir_all(&sub).unwrap();

        let abs = resolve_flow_path(&sub, "/etc/passwd").unwrap_err();
        assert!(abs.contains("relative to the component root"), "got: {abs}");
        let up = resolve_flow_path(&sub, "../outside.yaml").unwrap_err();
        assert!(up.contains("escape the component root"), "got: {up}");
    }

    #[test]
    fn resolve_flow_path_reports_a_missing_flow() {
        let root = tmpdir("missing");
        std::fs::create_dir_all(&root).unwrap();
        let e = resolve_flow_path(&root, "qc/flows/nope.yaml").unwrap_err();
        assert!(e.contains("nav_flow file not found"), "got: {e}");
    }

    /// Write a flow at `<root>/qc/flows/login.yaml` with the given appId.
    fn flow_at(root: &Path, app_id: &str) {
        std::fs::create_dir_all(root.join("qc/flows")).unwrap();
        std::fs::write(
            root.join("qc/flows/login.yaml"),
            format!("appId: {app_id}\n---\n- launchApp\n"),
        )
        .unwrap();
    }

    #[test]
    fn validate_flow_returns_the_absolute_path_when_everything_matches() {
        let root = tmpdir("val_ok");
        flow_at(&root, "com.example.app");
        let p = validate_flow(&root, "qc/flows/login.yaml", "com.example.app").unwrap();
        assert!(p.ends_with("qc/flows/login.yaml"), "got {}", p.display());
    }

    #[test]
    fn validate_flow_rejects_an_app_id_that_is_not_the_package() {
        let root = tmpdir("val_mismatch");
        flow_at(&root, "com.other.app");
        let e = validate_flow(&root, "qc/flows/login.yaml", "com.example.app").unwrap_err();
        assert!(e.contains("com.other.app") && e.contains("com.example.app"), "got: {e}");
        assert!(e.contains("qc/flows/login.yaml"), "error must name the flow: {e}");
    }

    #[test]
    fn validate_flow_names_the_flow_when_the_app_id_header_is_missing() {
        let root = tmpdir("val_noheader");
        std::fs::create_dir_all(root.join("qc/flows")).unwrap();
        std::fs::write(root.join("qc/flows/login.yaml"), "- launchApp\n").unwrap();
        let e = validate_flow(&root, "qc/flows/login.yaml", "com.example.app").unwrap_err();
        assert!(e.contains("appId"), "got: {e}");
        assert!(e.contains("qc/flows/login.yaml"), "error must name the flow: {e}");
    }

    #[test]
    fn validate_flow_rejects_a_path_that_escapes_the_component_root() {
        let root = tmpdir("val_escape");
        let sub = root.join("cmp");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("outside.yaml"), "appId: com.example.app\n").unwrap();
        let e = validate_flow(&sub, "../outside.yaml", "com.example.app").unwrap_err();
        assert!(e.contains("escape the component root"), "got: {e}");
    }

    #[test]
    fn validate_flow_rejects_an_absolute_path() {
        let root = tmpdir("val_abs");
        std::fs::create_dir_all(&root).unwrap();
        let e = validate_flow(&root, "/etc/passwd", "com.example.app").unwrap_err();
        assert!(e.contains("relative to the component root"), "got: {e}");
    }

    #[test]
    fn validate_flow_reports_a_missing_file() {
        let root = tmpdir("val_missing");
        std::fs::create_dir_all(&root).unwrap();
        let e = validate_flow(&root, "qc/flows/nope.yaml", "com.example.app").unwrap_err();
        assert!(e.contains("nav_flow file not found"), "got: {e}");
    }

    #[test]
    fn run_flow_ok_on_success() {
        let mut calls: Vec<String> = Vec::new();
        let mut run = |bin: &str, args: &[String], _cwd: &Path| -> Result<(), String> {
            calls.push(format!("{bin} {}", args.join(" ")));
            Ok(())
        };
        run_flow(Path::new("/repo/qc/flows/login.yaml"), Path::new("/repo"), &[], &mut run).unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("maestro test "));
        assert!(calls[0].contains("login.yaml"));
    }

    #[test]
    fn run_flow_maps_failure_to_typed_error() {
        let mut run = |_bin: &str, _args: &[String], _cwd: &Path| -> Result<(), String> {
            Err("maestro exited with exit status: 1".into())
        };
        let e = run_flow(Path::new("/repo/qc/flows/login.yaml"), Path::new("/repo"), &[], &mut run).unwrap_err();
        assert!(e.contains("maestro flow failed"), "got: {e}");
        assert!(e.contains("login.yaml"), "error must name the flow file: {e}");
    }

    #[test]
    fn flow_contract_names_the_exact_path_and_package_as_literals() {
        let c = flow_contract("qc/flows/destinations.yaml", "com.bugsquad.lumen.debug");
        assert!(c.contains("qc/flows/destinations.yaml"), "must name the exact path");
        assert!(c.contains("appId: com.bugsquad.lumen.debug"), "must give the literal header line");
    }

    #[test]
    fn flow_contract_includes_a_worked_example() {
        let c = flow_contract("qc/flows/login.yaml", "com.example.app");
        assert!(c.contains("launchApp"), "example must show launchApp");
        assert!(c.contains("assertVisible"), "example must show assertVisible");
        assert!(c.contains("```yaml"), "example must be a fenced yaml block");
    }

    #[test]
    fn maestro_test_argv_passes_params_before_the_flow() {
        assert_eq!(maestro_test_argv("/f.yaml", &[]), vec!["maestro", "test", "/f.yaml"]);
        assert_eq!(
            maestro_test_argv("/f.yaml", &[("password".to_string(), "s3cr3t".to_string())]),
            vec!["maestro", "test", "-e", "password=s3cr3t", "/f.yaml"]
        );
        assert_eq!(
            maestro_test_argv("/f.yaml", &[("a".into(), "1".into()), ("b".into(), "2".into())]),
            vec!["maestro", "test", "-e", "a=1", "-e", "b=2", "/f.yaml"]
        );
    }

    #[test]
    fn flow_params_finds_distinct_references_in_order() {
        let src = "appId: com.x\n---\n- launchApp\n- inputText: \"${email}\"\n- inputText: \"${password}\"\n- tapOn: \"Log in\"\n- inputText: \"${email}\"\n- assertVisible: \"Home\"\n";
        assert_eq!(flow_params(src), vec!["email".to_string(), "password".to_string()], "distinct, first-seen order");
        assert!(flow_params("appId: com.x\n---\n- launchApp\n").is_empty(), "no params");
        assert!(flow_params("- tapOn: \"a ${ } b\"").is_empty(), "empty name is not a param");
    }

    #[test]
    fn run_flow_forwards_params_to_the_command() {
        let mut seen: Vec<Vec<String>> = Vec::new();
        let mut run = |bin: &str, args: &[String], _cwd: &Path| -> Result<(), String> {
            let mut v = vec![bin.to_string()];
            v.extend(args.iter().cloned());
            seen.push(v);
            Ok(())
        };
        run_flow(Path::new("/f.yaml"), Path::new("/cwd"), &[("password".into(), "s3cr3t".into())], &mut run).unwrap();
        assert_eq!(seen, vec![maestro_test_argv("/f.yaml", &[("password".into(), "s3cr3t".into())])]);
    }
}
