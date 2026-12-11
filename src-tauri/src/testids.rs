//! Failure identities parsed from normal Go and Cargo test output.
//!
//! Pure string scanning, no I/O besides `go_module`. A story's failures are
//! compared with the base branch's by `Failure::matches`, so identical ids on
//! both sides are pre-existing breakage rather than the story's fault.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Test,
    Build,
    Output,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Failure {
    pub id: String,
    pub kind: FailureKind,
    pub detail: Vec<String>,
}

impl Failure {
    pub fn test(id: &str) -> Failure {
        Failure { id: id.to_string(), kind: FailureKind::Test, detail: Vec::new() }
    }

    pub fn build(id: &str, detail: Vec<String>) -> Failure {
        Failure { id: id.to_string(), kind: FailureKind::Build, detail }
    }

    /// Same identity: equal `id` and `kind`; `Build` and `Output` also need equal `detail`.
    pub fn matches(&self, other: &Failure) -> bool {
        if self.id != other.id || self.kind != other.kind {
            return false;
        }
        match self.kind {
            FailureKind::Test => true,
            FailureKind::Build | FailureKind::Output => self.detail == other.detail,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedRun {
    /// Sorted and deduplicated.
    pub failures: Vec<Failure>,
    pub tests_ran: bool,
}

/// Most signal lines a check keeps (the first ones).
pub const MAX_SIGNAL_LINES: usize = 5000;

/// Progress-only signal lines get their own budget so pass-type noise cannot
/// push failure lines out of the first `MAX_SIGNAL_LINES`.
pub const MAX_PROGRESS_LINES: usize = 1000;

/// A signal line that only sets `tests_ran` or marks a package boundary
/// (pass/ok/skip/task lines), never carries a failure id.
pub fn is_progress_line(line: &str) -> bool {
    let line = line.trim_end();
    let t = line.trim_start();
    if t.starts_with("--- PASS:")
        || line.starts_with("ok  \t")
        || line.starts_with("?   \t")
        || line.starts_with("running ")
        || line.starts_with("test result:")
        || line.contains("tests completed")
    {
        return true;
    }
    if let Some(rest) = t.strip_prefix("> Task ") {
        return !rest.ends_with(" FAILED");
    }
    if let Some((_, rest)) = t.split_once(" > ") {
        return rest.ends_with(" PASSED") || rest.ends_with(" SKIPPED");
    }
    false
}

/// True for every line shape a parser in this module reads, so parsing only the
/// lines that pass equals parsing the whole output. Stateless: Go compile
/// errors are recognised by their `file.go:` position, not by the `# pkg` block
/// they sit in. Keep in step with the parsers.
pub fn is_signal_line(line: &str) -> bool {
    let line = line.trim_end();
    let t = line.trim_start();
    // Go
    if line.starts_with("# ")
        || t.starts_with("--- FAIL:")
        || t.starts_with("--- PASS:")
        || line.starts_with("ok  \t")
        || line.starts_with("?   \t")
        || line.starts_with("FAIL\t")
        || line == "FAIL"
        || t.starts_with("panic:")
        || t.contains(".go:")
        || t.starts_with("vet:")
    {
        return true;
    }
    // Cargo
    if (line.starts_with("running ") && (line.ends_with(" test") || line.ends_with(" tests")))
        || line.starts_with("test result:")
        || (line.starts_with("test ") && line.ends_with(" ... FAILED"))
        || (line.starts_with("---- ") && line.ends_with(" stdout ----"))
        || line.starts_with("error")
    {
        return true;
    }
    // Gradle console
    if line.contains("tests completed")
        || t.starts_with("> Task ")
        || t.starts_with("e: ")
        || t.contains(": error:")
    {
        return true;
    }
    if let Some((_, rest)) = t.split_once(" > ") {
        return [" FAILED", " PASSED", " SKIPPED"].iter().any(|s| rest.ends_with(s));
    }
    false
}

fn finish(set: BTreeSet<Failure>, tests_ran: bool) -> ParsedRun {
    ParsedRun { failures: set.into_iter().collect(), tests_ran }
}

/// The `module` line of `<wt>/go.mod`.
pub fn go_module(wt: &Path) -> Option<String> {
    let text = std::fs::read_to_string(wt.join("go.mod")).ok()?;
    text.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("module")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let m = rest.trim().trim_matches('"');
        (!m.is_empty()).then(|| m.to_string())
    })
}

fn go_pkg(pkg: &str, module: Option<&str>) -> String {
    match module {
        Some(m) if pkg == m => ".".to_string(),
        Some(m) => pkg
            .strip_prefix(m)
            .and_then(|r| r.strip_prefix('/'))
            .unwrap_or(pkg)
            .to_string(),
        None => pkg.to_string(),
    }
}

pub fn parse_go(lines: &[String], module: Option<&str>) -> ParsedRun {
    let mut out: BTreeSet<Failure> = BTreeSet::new();
    let mut tests_ran = false;
    let mut pending: Vec<String> = Vec::new();
    let mut block: Vec<String> = Vec::new();
    // Compile-error blocks keyed by package, in first-seen order.
    let mut order: Vec<String> = Vec::new();
    let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut handled: BTreeSet<String> = BTreeSet::new();
    let mut current: Option<String> = None;

    for raw in lines {
        let line = raw.trim_end();
        let trimmed = line.trim_start();

        if let Some(h) = line.strip_prefix("# ") {
            let mut name = h.trim();
            if name.ends_with(']') {
                if let Some(i) = name.rfind(" [") {
                    name = &name[..i];
                }
            }
            let pkg = go_pkg(name, module);
            if !errors.contains_key(&pkg) {
                order.push(pkg.clone());
                errors.insert(pkg.clone(), Vec::new());
            }
            current = Some(pkg);
            continue;
        }
        if trimmed.starts_with("--- FAIL:") || trimmed.starts_with("--- PASS:") {
            tests_ran = true;
            current = None;
            if let Some(rest) = trimmed.strip_prefix("--- FAIL:") {
                if let Some(name) = rest.trim().split(" (").next() {
                    if !name.is_empty() {
                        pending.push(name.to_string());
                    }
                }
            }
            continue;
        }
        if line.starts_with("ok  \t") {
            tests_ran = true;
            current = None;
            pending.clear();
            block.clear();
            continue;
        }
        if line.starts_with("?   \t") {
            current = None;
            block.clear();
            continue;
        }
        if line.starts_with("FAIL\t") {
            current = None;
            let parts: Vec<&str> = line.split('\t').collect();
            let head = parts.get(1).copied().unwrap_or("").trim();
            if head.ends_with("[build failed]") || head.ends_with("[setup failed]") {
                let name = head.rsplit_once(" [").map(|x| x.0).unwrap_or(head);
                let pkg = go_pkg(name.trim(), module);
                let detail = errors.get(&pkg).cloned().unwrap_or_default();
                out.insert(Failure::build(&format!("{pkg} (build)"), detail));
                handled.insert(pkg);
            } else if parts.len() >= 3 {
                tests_ran = true;
                let pkg = go_pkg(head, module);
                if pending.is_empty() {
                    let detail: Vec<String> = block
                        .iter()
                        .filter(|l| l.trim_start().starts_with("panic:"))
                        .map(|l| l.trim().to_string())
                        .collect();
                    out.insert(Failure::build(&format!("{pkg} (package)"), detail));
                } else {
                    for t in &pending {
                        out.insert(Failure::test(&format!("{pkg}.{t}")));
                    }
                }
            }
            pending.clear();
            block.clear();
            continue;
        }
        if line == "FAIL" {
            current = None;
            continue;
        }
        if let Some(pkg) = &current {
            if !trimmed.is_empty() {
                if let Some(v) = errors.get_mut(pkg) {
                    v.push(trimmed.to_string());
                }
            }
            continue;
        }
        block.push(line.to_string());
    }

    for pkg in order {
        if !handled.contains(&pkg) {
            let detail = errors.remove(&pkg).unwrap_or_default();
            out.insert(Failure::build(&format!("{pkg} (build)"), detail));
        }
    }
    finish(out, tests_ran)
}

pub fn parse_cargo(lines: &[String]) -> ParsedRun {
    let mut out: BTreeSet<Failure> = BTreeSet::new();
    let mut tests_ran = false;
    let mut errs: Vec<String> = Vec::new();

    for raw in lines {
        let line = raw.trim_end();
        if (line.starts_with("running ") && (line.ends_with(" test") || line.ends_with(" tests")))
            || line.starts_with("test result:")
        {
            tests_ran = true;
        } else if let Some(rest) = line.strip_prefix("test ") {
            if let Some(path) = rest.strip_suffix(" ... FAILED") {
                out.insert(Failure::test(path.trim()));
            }
        } else if let Some(rest) = line.strip_prefix("---- ") {
            if let Some(path) = rest.strip_suffix(" stdout ----") {
                out.insert(Failure::test(path.trim()));
            }
        } else if let Some(rest) = line.strip_prefix("error: could not compile `") {
            let krate = rest.split('`').next().unwrap_or("");
            out.insert(Failure::build(&format!("{krate} (build)"), std::mem::take(&mut errs)));
        } else if line.starts_with("error[")
            || (line.starts_with("error:")
                && !line.starts_with("error: test failed")
                && !line.starts_with("error: aborting"))
        {
            errs.push(line.to_string());
        }
    }
    finish(out, tests_ran)
}

const JUNIT_MAX_DEPTH: usize = 8;

fn collect_junit(dir: &Path, depth: usize, in_results: bool, cutoff: std::time::SystemTime, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let path = e.path();
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().to_string();
        if ft.is_dir() {
            if depth >= JUNIT_MAX_DEPTH || matches!(name.as_str(), ".git" | ".gradle" | "node_modules") {
                continue;
            }
            // `test-results` counts only directly under a `build` directory.
            let enters = in_results
                || (name == "test-results"
                    && dir.file_name().is_some_and(|n| n == "build"));
            collect_junit(&path, depth + 1, enters, cutoff, out);
        } else if in_results && ft.is_file() && name.starts_with("TEST-") && name.ends_with(".xml") {
            let fresh = e.metadata().and_then(|m| m.modified()).is_ok_and(|m| m >= cutoff);
            if fresh {
                out.push(path);
            }
        }
    }
}

/// Failures from `**/build/test-results/**/TEST-*.xml` written at or after
/// `since` (minus 1 s of clock slack). `None` when no fresh report exists.
pub fn parse_junit_dir(wt: &Path, since: std::time::SystemTime) -> Option<ParsedRun> {
    let cutoff = since.checked_sub(std::time::Duration::from_secs(1)).unwrap_or(since);
    let mut files = Vec::new();
    collect_junit(wt, 0, false, cutoff, &mut files);
    if files.is_empty() {
        return None;
    }
    let mut out: BTreeSet<Failure> = BTreeSet::new();
    let mut parsed_any = false;
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let Ok(doc) = roxmltree::Document::parse(&text) else { continue };
        parsed_any = true;
        for tc in doc.descendants().filter(|n| n.has_tag_name("testcase")) {
            let bad = tc.children().any(|c| c.has_tag_name("failure") || c.has_tag_name("error"));
            if bad {
                let class = tc.attribute("classname").unwrap_or("");
                let name = tc.attribute("name").unwrap_or("");
                let id = if class.is_empty() { name.to_string() } else { format!("{class}.{name}") };
                out.insert(Failure::test(&id));
            }
        }
    }
    parsed_any.then(|| finish(out, true))
}

/// Gradle console: `Class > test FAILED` lines and failed `compile` tasks.
pub fn parse_gradle_console(lines: &[String]) -> ParsedRun {
    let mut out: BTreeSet<Failure> = BTreeSet::new();
    let mut tests_ran = false;
    let mut errs: Vec<String> = Vec::new();

    for raw in lines {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if line.contains("tests completed") {
            tests_ran = true;
        }
        if let Some(rest) = trimmed.strip_prefix("> Task ") {
            if let Some(path) = rest.strip_suffix(" FAILED") {
                let path = path.trim();
                let task = path.rsplit(':').next().unwrap_or(path);
                if task.to_lowercase().contains("compile") {
                    out.insert(Failure::build(&format!("{path} (compile)"), std::mem::take(&mut errs)));
                }
            }
            errs.clear();
            continue;
        }
        if let Some((class, rest)) = trimmed.split_once(" > ") {
            for status in [" FAILED", " PASSED", " SKIPPED"] {
                if let Some(test) = rest.strip_suffix(status) {
                    tests_ran = true;
                    if status == " FAILED" && !class.is_empty() && !test.is_empty() && !class.contains(' ') {
                        out.insert(Failure::test(&format!("{class}.{}", test.trim())));
                    }
                    break;
                }
            }
            continue;
        }
        if trimmed.starts_with("e: ") || trimmed.contains(": error:") {
            errs.push(trimmed.to_string());
        }
    }
    finish(out, tests_ran)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn replace_tmp(line: &str, roots: &[String]) -> String {
    let mut s = line.to_string();
    for root in roots {
        let mut from = 0;
        while let Some(rel) = s[from..].find(root.as_str()) {
            let at = from + rel;
            let prev_ok = s[..at].chars().next_back().map_or(true, |c| !(is_word(c) || c == '.' || c == '-'));
            if !prev_ok {
                from = at + root.len();
                continue;
            }
            let end = s[at..].find(char::is_whitespace).map_or(s.len(), |e| at + e);
            s.replace_range(at..end, "<tmp>");
            from = at + "<tmp>".len();
        }
    }
    s
}

fn replace_addrs(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = rest.find("0x") {
        let hex = rest[i + 2..].chars().take_while(|c| matches!(c, '0'..='9' | 'a'..='f')).count();
        if hex == 0 {
            out.push_str(&rest[..i + 2]);
            rest = &rest[i + 2..];
        } else {
            out.push_str(&rest[..i]);
            out.push_str("<addr>");
            rest = &rest[i + 2 + hex..];
        }
    }
    out.push_str(rest);
    out
}

fn replace_durations(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let boundary = i == 0 || !is_word(chars[i - 1]);
        if boundary && chars[i].is_ascii_digit() {
            let mut j = i;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < chars.len() && chars[j] == '.' && chars[j + 1].is_ascii_digit() {
                j += 1;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
            }
            let unit = if chars[j..].starts_with(&['m', 's']) {
                2
            } else if j < chars.len() && (chars[j] == 's' || chars[j] == 'm') {
                1
            } else {
                0
            };
            if unit > 0 && !chars.get(j + unit).map_or(false, |c| is_word(*c)) {
                out.push_str("<dur>");
                i = j + unit;
                continue;
            }
            out.extend(&chars[i..j]);
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Makes a failure line comparable across worktrees and runs: relative paths,
/// no temp dirs, addresses or durations, no trailing whitespace.
pub fn normalize_line(line: &str, wt: &Path) -> String {
    let mut s = line.to_string();
    let mut roots = vec![wt.to_string_lossy().trim_end_matches('/').to_string()];
    if let Ok(c) = wt.canonicalize() {
        roots.push(c.to_string_lossy().trim_end_matches('/').to_string());
    }
    for r in roots.iter().filter(|r| !r.is_empty()) {
        s = s.replace(&format!("file://{r}/"), "").replace(&format!("{r}/"), "");
    }
    let mut tmp: Vec<String> = ["/private/var/folders/", "/var/folders/", "/tmp/"].iter().map(|x| x.to_string()).collect();
    if let Ok(t) = std::env::var("TMPDIR") {
        let t = t.trim_end_matches('/');
        if !t.is_empty() {
            tmp.push(format!("{t}/"));
        }
    }
    s = replace_tmp(&s, &tmp);
    s = replace_addrs(&s);
    s = replace_durations(&s);
    s.trim_end().to_string()
}

pub const FALLBACK_LINES: usize = 20;

/// One `Output` failure for a command that failed without any parseable id.
pub fn fallback_failure(cmd: &str, tail: &[String], wt: &Path) -> Failure {
    let hot = |l: &&String| {
        let low = l.to_lowercase();
        ["error", "fail", "exception", "panic"].iter().any(|k| low.contains(k))
    };
    let mut picked: Vec<&String> = tail.iter().filter(hot).collect();
    if picked.is_empty() {
        picked = tail.iter().filter(|l| !l.trim().is_empty()).collect();
    }
    let skip = picked.len().saturating_sub(FALLBACK_LINES);
    let detail = picked[skip..].iter().map(|l| normalize_line(l, wt)).collect();
    Failure { id: format!("{cmd} (output)"), kind: FailureKind::Output, detail }
}

/// Every parser's failures for one command, as one `ParsedRun`.
pub fn parse_all(cmd: &str, signal: &[String], tail: &[String], wt: &Path, since: std::time::SystemTime, failed: bool) -> ParsedRun {
    let mut set: BTreeSet<Failure> = BTreeSet::new();
    let mut tests_ran = false;
    let mut add = |r: ParsedRun, only_build: bool| {
        tests_ran |= r.tests_ran;
        for f in r.failures {
            if !only_build || f.kind == FailureKind::Build {
                set.insert(f);
            }
        }
    };
    add(parse_go(signal, go_module(wt).as_deref()), false);
    add(parse_cargo(signal), false);
    let gradle = parse_gradle_console(signal);
    match parse_junit_dir(wt, since) {
        // Same source: the fresh reports own the test ids; the console still owns compile ids.
        Some(j) => {
            add(j, false);
            add(gradle, true);
        }
        None => add(gradle, false),
    }
    let failures: Vec<Failure> = set
        .into_iter()
        .map(|mut f| {
            if f.kind == FailureKind::Build {
                f.detail = f.detail.iter().map(|d| normalize_line(d, wt)).collect();
            }
            f
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if failed && failures.is_empty() {
        return ParsedRun { failures: vec![fallback_failure(cmd, tail, wt)], tests_ran };
    }
    ParsedRun { failures, tests_ran }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(|l| l.to_string()).collect()
    }

    const PROD_SQL: &str = include_str!("../tests/fixtures/checks/go_red_prod_sql.txt");
    const ALL: &str = include_str!("../tests/fixtures/checks/go_red_all.txt");
    const BUILD_FAILED: &str = include_str!("../tests/fixtures/checks/go_build_failed.txt");
    const SUBTESTS: &str = include_str!("../tests/fixtures/checks/go_subtests.txt");
    const CARGO: &str = include_str!("../tests/fixtures/checks/cargo_failed.txt");
    const GRADLE: &str = include_str!("../tests/fixtures/checks/gradle_bad_java_home.txt");

    #[test]
    fn go_red_base_fixture_yields_the_prod_sql_test() {
        let r = parse_go(&lines(PROD_SQL), Some("lumen-admin"));
        assert_eq!(
            r.failures,
            vec![Failure::test("cmd/prod-sql.TestSanitizeCanonicalArchivePreservesModeratorTrustTierSeed")]
        );
        assert!(r.tests_ran);
    }

    #[test]
    fn go_all_packages_fixture_marks_tests_ran_and_lists_every_failure() {
        let r = parse_go(&lines(ALL), Some("lumen-admin"));
        let ids: Vec<&str> = r.failures.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "cmd/destination-catalog.TestCollectLoadsReviewedEvidenceBeforeSourceCollection",
                "cmd/destination-catalog.TestCollectRejectsMissingUserAgent",
                "cmd/destination-catalog.TestFormsCommandRendersCatalogRowsToRequestedWorkspaceOutput",
                "cmd/prod-sql.TestSanitizeCanonicalArchivePreservesModeratorTrustTierSeed",
            ]
        );
        assert!(r.failures.iter().all(|f| f.kind == FailureKind::Test));
        assert!(r.tests_ran);
    }

    #[test]
    fn go_subtests_and_parent_are_both_identities() {
        let r = parse_go(&lines(SUBTESTS), Some("lumen-admin"));
        assert_eq!(r.failures, vec![Failure::test("p.TestA"), Failure::test("p.TestA/sub")]);
        assert!(r.tests_ran);
    }

    #[test]
    fn go_build_failed_package_is_pkg_build_with_its_errors() {
        let r = parse_go(&lines(BUILD_FAILED), Some("lumen-admin"));
        assert_eq!(
            r.failures,
            vec![Failure::build(
                "internal/x (build)",
                vec!["internal/x/a.go:3:2: undefined: y".to_string()]
            )]
        );
        assert!(!r.tests_ran);
    }

    #[test]
    fn go_build_only_output_still_yields_build_ids() {
        let out = lines("# lumen-admin/internal/z\ninternal/z/b.go:7:1: syntax error\n");
        let r = parse_go(&out, Some("lumen-admin"));
        assert_eq!(
            r.failures,
            vec![Failure::build("internal/z (build)", vec!["internal/z/b.go:7:1: syntax error".to_string()])]
        );
        assert!(!r.tests_ran);
    }

    #[test]
    fn go_package_failure_without_tests_is_package_id_and_root_is_dot() {
        let out = lines("panic: boom [recovered]\n\tpanic: boom\nFAIL\tlumen-admin\t0.1s\n");
        let r = parse_go(&out, Some("lumen-admin"));
        assert_eq!(r.failures.len(), 1);
        assert_eq!(r.failures[0].id, ". (package)");
        assert_eq!(r.failures[0].detail, vec!["panic: boom [recovered]", "panic: boom"]);
        assert!(r.tests_ran);
    }

    #[test]
    fn go_module_reads_go_mod() {
        let dir = std::env::temp_dir().join(format!("mezkaa-testids-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("go.mod"), "// c\nmodule lumen-admin\n\ngo 1.22\n").unwrap();
        assert_eq!(go_module(&dir), Some("lumen-admin".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(go_module(&dir), None);
    }

    #[test]
    fn cargo_failed_tests_from_lines_and_failures_block() {
        let r = parse_cargo(&lines(CARGO));
        assert_eq!(
            r.failures,
            vec![Failure::test("tests::fails_one"), Failure::test("tests::fails_two")]
        );
        assert!(r.tests_ran);
    }

    #[test]
    fn cargo_compile_error_is_crate_build() {
        let out = lines(
            "   Compiling demo v0.1.0\nerror[E0425]: cannot find value `x` in this scope\n --> src/lib.rs:2:5\nerror: could not compile `demo` (lib test) due to 1 previous error\n",
        );
        let r = parse_cargo(&out);
        assert_eq!(
            r.failures,
            vec![Failure::build(
                "demo (build)",
                vec!["error[E0425]: cannot find value `x` in this scope".to_string()]
            )]
        );
        assert!(!r.tests_ran);
    }

    #[test]
    fn parsers_ignore_unrelated_lines() {
        assert_eq!(parse_go(&lines(GRADLE), Some("m")), ParsedRun::default());
        assert_eq!(parse_cargo(&lines(GRADLE)), ParsedRun::default());
    }

    const GRADLE_TEST: &str = include_str!("../tests/fixtures/checks/gradle_test_failed.txt");
    const GRADLE_COMPILE: &str = include_str!("../tests/fixtures/checks/gradle_compile_failed.txt");

    fn fixture_junit_src() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/checks/junit/composeApp/build/test-results/testDebugUnitTest/TEST-org.lumen.FooTest.xml")
    }

    /// A fresh temp worktree holding a copy of the JUnit fixture under `<sub>/build/test-results/...`.
    fn temp_wt(tag: &str, sub: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let wt = std::env::temp_dir().join(format!("mezkaa-junit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        let dir = wt.join(sub).join("build/test-results/testDebugUnitTest");
        std::fs::create_dir_all(&dir).unwrap();
        let dst = dir.join("TEST-org.lumen.FooTest.xml");
        std::fs::copy(fixture_junit_src(), &dst).unwrap();
        // `copy` may keep the fixture's old mtime; the report must look freshly written.
        set_mtime(&dst, std::time::SystemTime::now());
        (wt, dst)
    }

    fn set_mtime(p: &Path, t: std::time::SystemTime) {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(t).unwrap();
    }

    #[test]
    fn junit_failures_and_errors_become_class_dot_test() {
        let (wt, _) = temp_wt("basic", "composeApp");
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let r = parse_junit_dir(&wt, since).expect("fresh report");
        assert_eq!(
            r.failures,
            vec![
                Failure::test("org.lumen.FooTest.blowsUp"),
                Failure::test("org.lumen.FooTest.fails"),
            ]
        );
        assert!(r.tests_ran);
        std::fs::remove_dir_all(&wt).unwrap();
    }

    #[test]
    fn junit_ignores_reports_older_than_the_command() {
        let (wt, f) = temp_wt("stale", "composeApp");
        let now = std::time::SystemTime::now();
        set_mtime(&f, now - std::time::Duration::from_secs(3600));
        assert_eq!(parse_junit_dir(&wt, now), None);
        set_mtime(&f, now);
        assert!(parse_junit_dir(&wt, now).is_some());
        std::fs::remove_dir_all(&wt).unwrap();
    }

    #[test]
    fn junit_walk_skips_dot_git_and_node_modules() {
        let (wt, _) = temp_wt("skip", ".git/x");
        let nm = wt.join("node_modules/y/build/test-results/t");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::copy(fixture_junit_src(), nm.join("TEST-a.xml")).unwrap();
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        assert_eq!(parse_junit_dir(&wt, since), None);
        std::fs::remove_dir_all(&wt).unwrap();
    }

    #[test]
    fn gradle_console_failed_lines_give_class_dot_test() {
        let r = parse_gradle_console(&lines(GRADLE_TEST));
        assert_eq!(
            r.failures,
            vec![
                Failure::test("org.lumen.FooTest.blowsUp"),
                Failure::test("org.lumen.FooTest.fails"),
            ]
        );
        assert!(r.tests_ran);
    }

    #[test]
    fn gradle_compile_failure_is_task_compile_with_its_e_lines() {
        let r = parse_gradle_console(&lines(GRADLE_COMPILE));
        assert_eq!(
            r.failures,
            vec![Failure::build(
                ":composeApp:compileDebugKotlinAndroid (compile)",
                vec![
                    "e: file:///work/composeApp/src/commonMain/kotlin/Foo.kt:10:5 Unresolved reference: bar".to_string(),
                    "e: file:///work/composeApp/src/commonMain/kotlin/Foo.kt:12:9 Type mismatch".to_string(),
                ]
            )]
        );
        assert!(!r.tests_ran);
    }

    #[test]
    fn matches_needs_detail_for_build_only() {
        assert!(Failure::test("a").matches(&Failure::test("a")));
        assert!(!Failure::test("a").matches(&Failure::build("a", vec![])));
        assert!(!Failure::build("a", vec!["x".into()]).matches(&Failure::build("a", vec!["y".into()])));
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_same_compile_error_in_two_worktrees_normalizes_equal_and_a_different_one_does_not() {
        let a = normalize_line("e: file:///A/wt/baseline-1/x/Foo.kt:3:5 Unresolved reference: bar", Path::new("/A/wt/baseline-1"));
        let b = normalize_line("e: file:///A/wt/story-S/x/Foo.kt:3:5 Unresolved reference: bar", Path::new("/A/wt/story-S"));
        let c = normalize_line("e: file:///A/wt/story-S/x/Foo.kt:3:5 Unresolved reference: baz", Path::new("/A/wt/story-S"));
        assert_eq!(a, b);
        assert_eq!(a, "e: x/Foo.kt:3:5 Unresolved reference: bar");
        assert_ne!(a, c);
    }

    #[test]
    fn normalize_strips_durations_addresses_and_temp_paths() {
        let wt = Path::new("/w");
        assert_eq!(normalize_line("--- FAIL: TestX (0.42s)", wt), "--- FAIL: TestX (<dur>)");
        assert_eq!(normalize_line("panic: x at 0xc000123abc", wt), "panic: x at <addr>");
        assert_eq!(normalize_line("open /tmp/abc123/f.txt: no such file  ", wt), "open <tmp> no such file");
        assert_eq!(normalize_line("in /private/var/folders/zz/T/x y", wt), "in <tmp> y");
        assert_eq!(normalize_line("took 12ms and 3m", wt), "took <dur> and <dur>");
        assert_eq!(normalize_line("src/tmp/x and 5mb", wt), "src/tmp/x and 5mb");
    }

    #[test]
    fn fallback_is_one_output_failure_with_the_error_lines() {
        let tail = s(&["starting", "ok step", "ERROR: boom at 0x1f", "done", "Fatal exception here"]);
        let f = fallback_failure("npm test", &tail, Path::new("/w"));
        assert_eq!(f.id, "npm test (output)");
        assert_eq!(f.kind, FailureKind::Output);
        assert_eq!(f.detail, vec!["ERROR: boom at <addr>".to_string(), "Fatal exception here".to_string()]);
        let none = fallback_failure("x", &s(&["a", "", "b"]), Path::new("/w"));
        assert_eq!(none.detail, vec!["a".to_string(), "b".to_string()]);
        let many: Vec<String> = (0..30).map(|i| format!("error {i}")).collect();
        let f = fallback_failure("x", &many, Path::new("/w"));
        assert_eq!(f.detail.len(), FALLBACK_LINES);
        assert_eq!(f.detail[0], "error 10");
    }

    #[test]
    fn parse_all_adds_no_fallback_when_ids_were_found_or_the_command_passed() {
        let wt = std::env::temp_dir().join(format!("mezkaa-pa-none-{}", std::process::id()));
        std::fs::create_dir_all(&wt).unwrap();
        let since = std::time::SystemTime::now();
        let tail = s(&["error: something"]);
        let passed = parse_all("c", &[], &tail, &wt, since, false);
        assert!(passed.failures.is_empty());
        let red = parse_all("c", &lines(CARGO), &tail, &wt, since, true);
        assert!(!red.failures.is_empty());
        assert!(red.failures.iter().all(|f| f.kind != FailureKind::Output));
        let unknown = parse_all("c", &[], &tail, &wt, since, true);
        assert_eq!(unknown.failures, vec![fallback_failure("c", &tail, &wt)]);
        std::fs::remove_dir_all(&wt).unwrap();
    }

    #[test]
    fn parse_all_prefers_fresh_junit_over_console_test_lines() {
        let (wt, _) = temp_wt("parseall", "composeApp");
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let console = s(&["org.lumen.OtherTest > nope FAILED"]);
        let r = parse_all("g", &console, &console, &wt, since, true);
        assert_eq!(
            r.failures,
            vec![Failure::test("org.lumen.FooTest.blowsUp"), Failure::test("org.lumen.FooTest.fails")]
        );
        // compile ids still come from the console, with normalized details
        let compile = lines(GRADLE_COMPILE);
        let r = parse_all("g", &compile, &compile, &wt, since, true);
        assert!(r.failures.iter().any(|f| f.kind == FailureKind::Build && f.id.ends_with("(compile)")));
        assert!(r.failures.iter().any(|f| f.id == "org.lumen.FooTest.fails"));
        std::fs::remove_dir_all(&wt).unwrap();
        // without junit, console test lines count
        let wt2 = std::env::temp_dir().join(format!("mezkaa-pa-nojunit-{}", std::process::id()));
        std::fs::create_dir_all(&wt2).unwrap();
        let r = parse_all("g", &console, &console, &wt2, since, true);
        assert_eq!(r.failures, vec![Failure::test("org.lumen.OtherTest.nope")]);
        std::fs::remove_dir_all(&wt2).unwrap();
    }
}
