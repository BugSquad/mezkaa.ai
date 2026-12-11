//! Suggested check commands for a new component, found by looking for known
//! manifests. It reads the disk only, changes nothing, and never puts text read
//! from a file into a command: only the fixed commands of its table and a
//! directory path relative to the root.

use crate::{toolchain, tools};
use serde::Serialize;
use std::path::Path;

const MAX_PACKAGE_JSON: u64 = 1024 * 1024;
const MAX_LISTED: usize = 5;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub command: String,
    pub found: String,
}

fn sug(command: impl Into<String>, found: impl Into<String>) -> Suggestion {
    Suggestion { command: command.into(), found: found.into() }
}

fn is_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.is_file()).unwrap_or(false)
}

/// `path` ready for a shell command line: plain as it is when it holds only
/// safe characters, single-quoted otherwise, `None` with a control character.
fn shell_path(path: &str) -> Option<String> {
    if path.chars().any(|c| c.is_control()) {
        return None;
    }
    // A leading `-` would be read as an option, so it gets a `./` in front.
    let path = if path.starts_with('-') { format!("./{path}") } else { path.to_string() };
    if path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')) {
        Some(path)
    } else {
        Some(tools::sh_quote(&path))
    }
}

fn package_manager(root: &Path) -> &'static str {
    let has = |n: &str| root.join(n).exists();
    if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else if has("bun.lock") || has("bun.lockb") {
        "bun"
    } else {
        "npm"
    }
}

/// (has a string `scripts.build`, has a usable `scripts.test`).
fn package_scripts(root: &Path) -> (bool, bool) {
    let p = root.join("package.json");
    let Ok(meta) = std::fs::symlink_metadata(&p) else { return (false, false) };
    if !meta.is_file() || meta.len() > MAX_PACKAGE_JSON {
        return (false, false);
    }
    let Ok(text) = std::fs::read_to_string(&p) else { return (false, false) };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else { return (false, false) };
    let Some(scripts) = json.get("scripts").and_then(|s| s.as_object()) else { return (false, false) };
    let build = scripts.get("build").map(|b| b.is_string()).unwrap_or(false);
    let test = scripts
        .get("test")
        .and_then(|t| t.as_str())
        .map(|t| !t.contains("no test specified"))
        .unwrap_or(false);
    (build, test)
}

pub fn suggest(root: &Path) -> Vec<Suggestion> {
    let mut out = Vec::new();

    // Swift: root package first, then up to five below the root.
    let mut below = 0;
    for dir in toolchain::swift_package_dirs(root) {
        if dir.as_os_str().is_empty() {
            out.push(sug("swift build", "Swift package"));
            out.push(sug("swift test", "Swift package"));
            continue;
        }
        if below >= MAX_LISTED {
            continue;
        }
        let rel = dir.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        if let Some(q) = shell_path(&rel) {
            out.push(sug(format!("swift test --package-path {q}"), format!("Swift package at {rel}")));
            below += 1;
        }
    }

    // Rust.
    if is_file(&root.join("Cargo.toml")) {
        out.push(sug("cargo test", "Rust crate"));
    } else if let Ok(entries) = std::fs::read_dir(root) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| !n.starts_with('.') && n != "target" && !toolchain::SKIP_DIRS.contains(&n.as_str()))
            .filter(|n| is_file(&root.join(n).join("Cargo.toml")))
            .collect();
        names.sort();
        let mut listed = 0;
        for n in names {
            if listed >= MAX_LISTED {
                break;
            }
            if let Some(q) = shell_path(&format!("{n}/Cargo.toml")) {
                out.push(sug(format!("cargo test --manifest-path {q}"), format!("Rust crate at {n}")));
                listed += 1;
            }
        }
    }

    if is_file(&root.join("go.mod")) {
        out.push(sug("go build ./...", "Go module"));
        out.push(sug("go test ./...", "Go module"));
    }
    if is_file(&root.join("gradlew")) {
        out.push(sug("./gradlew build", "Gradle wrapper"));
    }
    if is_file(&root.join("pubspec.yaml")) {
        out.push(sug("flutter analyze", "Flutter project"));
        out.push(sug("flutter test", "Flutter project"));
    }
    let (build, test) = package_scripts(root);
    if build || test {
        let pm = package_manager(root);
        if build {
            out.push(sug(format!("{pm} run build"), "package.json build script"));
        }
        if test {
            out.push(sug(format!("{pm} test"), "package.json test script"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mezkaa_suggest_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn cmds(root: &Path) -> Vec<String> {
        suggest(root).into_iter().map(|s| s.command).collect()
    }

    const NO_TEST: &str = r#"{"scripts":{"build":"vite build","test":"echo \"Error: no test specified\" && exit 1"}}"#;

    #[test]
    fn empty_directory_gives_nothing() {
        let r = tmp("empty");
        assert_eq!(suggest(&r), vec![]);
    }

    #[test]
    fn nested_swift_package() {
        let r = tmp("nested");
        put(&r, "Packages/TidepoolCore/Package.swift", "");
        assert_eq!(
            suggest(&r),
            vec![Suggestion {
                command: "swift test --package-path Packages/TidepoolCore".into(),
                found: "Swift package at Packages/TidepoolCore".into()
            }]
        );
    }

    #[test]
    fn root_swift_package() {
        let r = tmp("rootswift");
        put(&r, "Package.swift", "");
        let s = suggest(&r);
        assert_eq!(s.iter().map(|x| x.command.as_str()).collect::<Vec<_>>(), ["swift build", "swift test"]);
        assert!(s.iter().all(|x| x.found == "Swift package"));
    }

    #[test]
    fn at_most_five_nested_packages() {
        let r = tmp("seven");
        for i in 1..=7 {
            put(&r, &format!("p{i}/Package.swift"), "");
        }
        let c = cmds(&r);
        assert_eq!(c.len(), 5);
        assert_eq!(c[0], "swift test --package-path p1");
        assert_eq!(c[4], "swift test --package-path p5");
    }

    #[test]
    fn odd_names_are_quoted_and_newlines_dropped() {
        let r = tmp("quote");
        put(&r, "My Pkgs/Core/Package.swift", "");
        put(&r, "bad\nname/Package.swift", "");
        assert_eq!(cmds(&r), vec!["swift test --package-path 'My Pkgs/Core'"]);
    }

    #[test]
    fn non_ascii_and_quote_names_are_one_shell_word() {
        let r = tmp("quote2");
        put(&r, "it's/Package.swift", "");
        put(&r, "caf\u{e9}/Package.swift", "");
        let c = cmds(&r);
        assert!(c.contains(&"swift test --package-path 'it'\\''s'".to_string()), "{c:?}");
        assert!(c.contains(&"swift test --package-path 'caf\u{e9}'".to_string()), "{c:?}");
    }

    #[test]
    fn rust_crate_one_level_down_only_without_a_root_crate() {
        let r = tmp("rust");
        put(&r, "src-tauri/Cargo.toml", "");
        let s = suggest(&r);
        assert_eq!(s, vec![Suggestion {
            command: "cargo test --manifest-path src-tauri/Cargo.toml".into(),
            found: "Rust crate at src-tauri".into()
        }]);
        put(&r, "Cargo.toml", "");
        assert_eq!(cmds(&r), vec!["cargo test"]);
    }

    #[test]
    fn single_manifest_rows() {
        for (file, want) in [
            ("go.mod", vec!["go build ./...", "go test ./..."]),
            ("gradlew", vec!["./gradlew build"]),
            ("pubspec.yaml", vec!["flutter analyze", "flutter test"]),
        ] {
            let r = tmp("single");
            put(&r, file, "");
            assert_eq!(cmds(&r), want, "{file}");
        }
    }

    #[test]
    fn package_json_scripts_and_package_manager() {
        let r = tmp("pj");
        put(&r, "package.json", NO_TEST);
        assert_eq!(cmds(&r), vec!["npm run build"]);
        put(&r, "package.json", r#"{"scripts":{"build":"vite build","test":"vitest"}}"#);
        put(&r, "pnpm-lock.yaml", "");
        assert_eq!(cmds(&r), vec!["pnpm run build", "pnpm test"]);
        std::fs::remove_file(r.join("pnpm-lock.yaml")).unwrap();
        put(&r, "yarn.lock", "");
        assert_eq!(cmds(&r), vec!["yarn run build", "yarn test"]);
        std::fs::remove_file(r.join("yarn.lock")).unwrap();
        put(&r, "bun.lockb", "");
        assert_eq!(cmds(&r), vec!["bun run build", "bun test"]);
    }

    #[test]
    fn bad_package_json_gives_nothing_and_other_rows_still_answer() {
        for body in ["not json".to_string(), r#"{"scripts":[]}"#.to_string(), format!("{{\"scripts\":{{\"build\":\"x\"}},\"pad\":\"{}\"}}", "x".repeat(1_100_000))] {
            let r = tmp("badpj");
            put(&r, "package.json", &body);
            assert_eq!(suggest(&r), vec![]);
            put(&r, "go.mod", "");
            assert_eq!(cmds(&r), vec!["go build ./...", "go test ./..."]);
        }
    }

    #[test]
    fn manifests_must_be_regular_files() {
        let r = tmp("regular");
        std::fs::create_dir_all(r.join("go.mod")).unwrap();
        assert_eq!(suggest(&r), vec![]);
        #[cfg(unix)]
        {
            let outside = tmp("regular_outside");
            put(&outside, "Cargo.toml", "");
            let r2 = tmp("regular_link");
            std::os::unix::fs::symlink(outside.join("Cargo.toml"), r2.join("Cargo.toml")).unwrap();
            assert_eq!(suggest(&r2), vec![]);
        }
    }

    #[test]
    fn a_leading_dash_gets_dot_slash() {
        let r = tmp("dash");
        put(&r, "-foo/Package.swift", "");
        assert_eq!(cmds(&r), vec!["swift test --package-path ./-foo"]);
        let r2 = tmp("dash_rust");
        put(&r2, "-foo/Cargo.toml", "");
        assert_eq!(cmds(&r2), vec!["cargo test --manifest-path ./-foo/Cargo.toml"]);
    }

    #[test]
    fn swift_commands_come_before_go() {
        let r = tmp("order");
        put(&r, "Package.swift", "");
        put(&r, "go.mod", "");
        assert_eq!(cmds(&r), vec!["swift build", "swift test", "go build ./...", "go test ./..."]);
    }

    #[test]
    fn script_text_never_reaches_a_command() {
        let r = tmp("inject");
        put(&r, "package.json", r#"{"scripts":{"build":"rm -rf /","test":"rm -rf /"}}"#);
        let c = cmds(&r);
        assert_eq!(c, vec!["npm run build", "npm test"]);
        assert!(c.iter().all(|x| !x.contains("rm")));
    }
}
