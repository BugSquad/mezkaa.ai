//! The intervention contract (Part 1C): what a blocker is, how it is
//! fingerprinted, the Orchestrator's grant/repair/park answer with its
//! fail-closed validation, the closed rules for which paths a grant may open,
//! and the consult and repair prompts (the consult prompt carries the story text
//! and the Judge's rulings). Pure: paths are compared lexically (no
//! filesystem access), `home` and `tmp` come in as parameters.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::keepalive::Step;
use crate::stories::ParsedStory;

#[derive(Clone, Debug, PartialEq)]
pub enum BlockerKind { Permission, HookBlocked, Stuck, ChecksStuck, MergeConflict }

#[derive(Clone, Debug, PartialEq)]
pub struct Blocker {
    pub kind: BlockerKind,
    /// The step to resume after a grant or repair.
    pub step: Step,
    pub detail: String,
    pub signature: String,
    /// The blocker came from an author/fix run that completed: its work is
    /// committed and Mezkaa's checks passed, but the sandbox refused a write
    /// to a grantable path (Task 20). Such a blocker never parks: a consult
    /// that does not grant sends the story on to review.
    pub completed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Intervention {
    Grant { paths: Vec<PathBuf>, note: String },
    Repair { instruction: String },
    Park { why: String },
}

fn kind_name(kind: &BlockerKind) -> &'static str {
    match kind {
        BlockerKind::Permission => "permission",
        BlockerKind::HookBlocked => "hook blocked",
        BlockerKind::Stuck => "stuck",
        BlockerKind::ChecksStuck => "checks stuck",
        BlockerKind::MergeConflict => "merge conflict",
    }
}

/// Failing check names (`check \`<cmd>\``) found in `detail`, sorted and deduped.
fn failing_checks(detail: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = detail;
    while let Some(i) = rest.find("check `") {
        let after = &rest[i + "check `".len()..];
        match after.find('`') {
            Some(j) => {
                out.push(format!("check `{}`", &after[..j]));
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out.sort();
    out.dedup();
    out
}

/// True for a hash-like path segment: a hex run of 8+ chars with an optional
/// one-letter suffix (`-d`, `-a`), as in Go's build cache file names.
fn is_hash_segment(seg: &str) -> bool {
    let body = match seg.rsplit_once('-') {
        Some((b, suffix)) if suffix.len() == 1 && suffix.chars().all(|c| c.is_ascii_alphabetic()) => b,
        _ => seg,
    };
    body.len() >= 8 && body.chars().all(|c| c.is_ascii_hexdigit())
}

/// Rewrite each absolute path in `line` to its cache directory: hash-like
/// segments (and Go's two-hex-char subdirs under `go-build`) and the final
/// file-name component are dropped, so one refused cache dir has one key
/// however many files it refuses.
fn strip_path_noise(line: &str) -> String {
    line.split_whitespace()
        .map(|tok| {
            if !tok.contains('/') {
                return tok.to_string();
            }
            let core = tok.trim_end_matches([':', ';', ',', ')']);
            let tail = &tok[core.len()..];
            let mut segs: Vec<&str> = core.split('/').collect();
            if segs.len() > 2 {
                segs.pop();
            }
            let mut kept: Vec<&str> = Vec::new();
            for seg in segs {
                let go_sub = kept.last() == Some(&"go-build") && seg.len() == 2 && seg.chars().all(|c| c.is_ascii_hexdigit());
                if !is_hash_segment(seg) && !go_sub {
                    kept.push(seg);
                }
            }
            format!("{}{}", kept.join("/"), tail)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A stable fingerprint of a blocker, so the same blocker is recognised twice.
pub fn signature(kind: &BlockerKind, detail: &str) -> String {
    if *kind == BlockerKind::MergeConflict {
        return "merge conflict".to_string();
    }
    if *kind == BlockerKind::ChecksStuck {
        let checks = failing_checks(detail);
        if !checks.is_empty() {
            return format!("{}: {}", kind_name(kind), checks.join("; "));
        }
    }
    let norm = |t: &str| -> String {
        let nd: String = t.to_lowercase().chars().filter(|c| !c.is_ascii_digit()).collect();
        nd.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let has_content = |t: &str| t.chars().any(|c| c.is_alphabetic());
    let prep = |t: &str| -> String {
        if *kind == BlockerKind::Permission { strip_path_noise(t) } else { t.to_string() }
    };
    let mut collapsed = detail.lines().map(|l| norm(&prep(l))).find(|l| has_content(l)).unwrap_or_default();
    if collapsed.is_empty() {
        collapsed = norm(&prep(detail));
    }
    let cut: String = collapsed.chars().take(120).collect();
    format!("{}: {}", kind_name(kind), cut)
}

/// First components of home paths that are never grantable.
const REFUSED_FIRST: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".kube", ".docker", ".config", ".local", ".claude", ".codex",
    ".netrc", ".npmrc", ".git-credentials", ".gitconfig", ".zshrc", ".zprofile", ".zshenv",
    ".bashrc", ".bash_profile", ".profile", ".mezkaa", ".zlogin", ".zlogout", ".bash_login",
    ".bash_logout", ".zsh_history", ".bash_history", ".rustup",
];

/// Toolchain and shell-plugin homes: anything under them can be run later
/// (`~/.cargo/env`, shims, plugins) without a `bin` in its path, so none is
/// grantable at any depth, except `TOOLCHAIN_CACHES`.
const TOOLCHAIN_HOMES: &[&str] = &[
    ".cargo", ".nvm", ".oh-my-zsh", ".sdkman", ".bun", ".deno", ".volta", ".pyenv", ".rbenv", ".asdf",
];

/// The download caches under a toolchain home that stay grantable, as
/// `(home, second component)`.
const TOOLCHAIN_CACHES: &[(&str, &str)] = &[(".cargo", "registry"), (".cargo", "git")];

fn expand(raw: &str, home: &Path, tmp: &Path) -> PathBuf {
    let raw = raw.trim();
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    if raw == "$TMPDIR" {
        return tmp.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("$TMPDIR/") {
        return tmp.join(rest);
    }
    PathBuf::from(raw)
}

/// Lowercased components, for case-insensitive lexical comparison (APFS and
/// NTFS are case-insensitive by default, so `~/.SSH` is `~/.ssh`).
fn lc_comps(p: &Path) -> Vec<String> {
    p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}

/// A path the Orchestrator may add to `WorkerPolicy::writable`, or why not.
pub fn grantable_writable(raw: &str, home: &Path, tmp: &Path) -> Result<PathBuf, String> {
    let path = expand(raw, home, tmp);
    let refuse = |why: &str| Err(format!("`{raw}` is not grantable: {why}"));
    if !path.is_absolute() {
        return refuse("not an absolute path");
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return refuse("contains `..`");
    }
    // Rebuild from components so interior `.` and repeated separators vanish.
    let path: PathBuf = path.components().filter(|c| !matches!(c, Component::CurDir)).collect();
    let lc = lc_comps(&path);
    let (lh, lt) = (lc_comps(home), lc_comps(tmp));
    let in_tmp = lc.len() > lt.len() && lc.starts_with(&lt);
    if !in_tmp {
        if !(lc.len() > lh.len() && lc.starts_with(&lh)) {
            return refuse("must be strictly inside the home or temp directory");
        }
        let rel = &lc[lh.len()..];
        let first = rel[0].as_str();
        if REFUSED_FIRST.contains(&first) {
            return refuse("secrets, shell config and tool settings are never opened");
        }
        if TOOLCHAIN_HOMES.contains(&first)
            && !rel.get(1).is_some_and(|second| TOOLCHAIN_CACHES.contains(&(first, second.as_str())))
        {
            return refuse("a toolchain home holds paths that run later; only its download caches are grantable");
        }
        let dot = first.starts_with('.');
        let cache = rel.len() >= 3 && rel[0] == "library" && rel[1] == "caches";
        if !dot && !cache {
            return refuse("only dot-directories and Library/Caches/<x> under home");
        }
        if rel.iter().any(|c| c == "bin") {
            return refuse("a `bin` directory would create execute-later paths");
        }
    }
    for entry in crate::sandbox::DENY_READ {
        let denied = match entry.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(entry),
        };
        let ld = lc_comps(&denied);
        if lc.starts_with(&ld) || ld.starts_with(&lc) {
            return refuse("it overlaps a protected secret path");
        }
    }
    Ok(path)
}

/// The absolute paths one sandbox-block line names in its refusal, in order.
/// `line` is a `StreamSignals::sandbox_blocks` entry, `"<refusal line> (in:
/// <command>)"`: only the refusal part is read, never the command. A path
/// starts at a `/` that opens the line or follows a space, quote, backtick,
/// `(` or `[`, and ends at whitespace, a quote, a backtick or a `:` (so
/// `open <p>: …`, `mkdir <p>: …` behind a `file.go:13: ` prefix,
/// `touch: <p>: …`, `zsh:1: operation not permitted: <p>` and the quoted
/// `Read-only file system: '<p>'` shapes all read). A path with a space in it
/// is cut at the space, and a path the line itself truncated is read as
/// far as it goes: that prefix can look grantable when the real path is not,
/// so it can start a consult that `validate` then refuses (the grant is gated
/// there, never here). The worst case is one wasted consult.
pub fn refused_paths(line: &str) -> Vec<PathBuf> {
    let refusal = line.split(" (in: ").next().unwrap_or(line);
    let ends = |c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ':');
    let mut out = Vec::new();
    let mut prev: Option<char> = None;
    let mut i = 0;
    while let Some(c) = refusal[i..].chars().next() {
        let opens = prev.is_none_or(|p| p.is_whitespace() || matches!(p, '\'' | '"' | '`' | '(' | '['));
        if c == '/' && opens {
            let rest = &refusal[i..];
            let len = rest.find(ends).unwrap_or(rest.len());
            let path = rest[..len].trim_end_matches([',', ';', ')', ']', '.']);
            if path.len() > 1 {
                out.push(PathBuf::from(path));
            }
            prev = rest[..len].chars().last();
            i += len;
            continue;
        }
        prev = Some(c);
        i += c.len_utf8();
    }
    out
}

/// `lc_comps` with macOS's `/private` prefix of `/var`, `/tmp` and `/etc`
/// dropped, so a refusal naming `/private/var/...` matches a `/var/...` root.
fn lc_comps_unprivate(p: &Path) -> Vec<String> {
    let mut c = lc_comps(p);
    if c.len() > 2 && c[0] == "/" && c[1] == "private" && matches!(c[2].as_str(), "var" | "tmp" | "etc") {
        c.remove(1);
    }
    c
}

/// Whether a refused `path` is one the Orchestrator could grant and the run
/// could not already write: it, or one of its ancestors, passes
/// [`grantable_writable`], and it is not under any of `writable` (the run's
/// write roots: its worktree, the defaults, the component's `[sandbox]
/// writable` and the story's grants), and not under any of `denied` (the
/// run's root denies: a grant cannot lift a deny). Lexical and
/// case-insensitive, like `grantable_writable`.
pub fn grantable_refusal(path: &Path, writable: &[PathBuf], denied: &[PathBuf], home: &Path, tmp: &Path) -> bool {
    if under_any(path, writable) || under_any(path, denied) {
        return false;
    }
    path.ancestors().any(|a| grantable_writable(&a.to_string_lossy(), home, tmp).is_ok())
}

/// Whether `path` is one of `roots` or under one: lexical, case-insensitive,
/// with macOS's `/private` prefix of `/var`, `/tmp` and `/etc` dropped.
pub fn under_any(path: &Path, roots: &[PathBuf]) -> bool {
    let lc = lc_comps_unprivate(path);
    roots.iter().any(|r| lc.starts_with(&lc_comps_unprivate(r)))
}

/// The sandbox-block lines of a run that name a grantable, not yet writable
/// path ([`grantable_refusal`]), each with the first such path, in order.
pub fn grantable_refusals(blocks: &[String], writable: &[PathBuf], denied: &[PathBuf], home: &Path, tmp: &Path) -> Vec<(String, PathBuf)> {
    blocks
        .iter()
        .filter_map(|l| {
            refused_paths(l).into_iter().find(|p| grantable_refusal(p, writable, denied, home, tmp)).map(|p| (l.clone(), p))
        })
        .collect()
}

/// Fail-closed check of the Orchestrator's answer for this blocker.
pub fn validate(json: &Value, blocker: &Blocker, home: &Path, tmp: &Path) -> Result<Intervention, Vec<String>> {
    let text = |k: &str| json.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("");
    match json.get("action").and_then(Value::as_str) {
        Some("grant") => {
            let mut errs = Vec::new();
            if blocker.kind != BlockerKind::Permission {
                errs.push("a grant is only allowed for a permission blocker".to_string());
            }
            let grants = json.get("grants").and_then(Value::as_array).cloned().unwrap_or_default();
            if grants.is_empty() {
                errs.push("a grant needs at least one entry in `grants`".to_string());
            }
            if grants.len() > 5 {
                errs.push("a grant may have at most 5 entries".to_string());
            }
            let mut paths: Vec<PathBuf> = Vec::new();
            for g in &grants {
                if g.get("kind").and_then(Value::as_str) != Some("writable") {
                    errs.push("every grant must have kind \"writable\"".to_string());
                    continue;
                }
                match g.get("path").and_then(Value::as_str) {
                    Some(p) => match grantable_writable(p, home, tmp) {
                        Ok(p) => {
                            if !paths.iter().any(|q| lc_comps(q) == lc_comps(&p)) {
                                paths.push(p);
                            }
                        }
                        Err(e) => errs.push(e),
                    },
                    None => errs.push("every grant needs a `path`".to_string()),
                }
            }
            if errs.is_empty() {
                Ok(Intervention::Grant { paths, note: text("why").to_string() })
            } else {
                Err(errs)
            }
        }
        Some("repair") => {
            let ins = text("instruction");
            if ins.is_empty() {
                Err(vec!["a repair needs a non-empty `instruction`".to_string()])
            } else if ins.chars().count() > 2000 {
                Err(vec!["the repair `instruction` is over 2000 characters".to_string()])
            } else {
                Ok(Intervention::Repair { instruction: ins.to_string() })
            }
        }
        Some("park") => {
            let why = text("why");
            if why.is_empty() {
                Err(vec!["a park needs a non-empty `why`".to_string()])
            } else if why.chars().count() > 2000 {
                Err(vec!["the park `why` is over 2000 characters".to_string()])
            } else {
                Ok(Intervention::Park { why: why.to_string() })
            }
        }
        _ => Err(vec!["`action` must be \"grant\", \"repair\" or \"park\"".to_string()]),
    }
}

pub fn parse_and_validate(text: &str, blocker: &Blocker, home: &Path, tmp: &Path) -> Result<Intervention, Vec<String>> {
    let value = crate::run_plan::extract_json(text)
        .ok_or_else(|| vec!["the answer contains no JSON object".to_string()])?;
    validate(&value, blocker, home, tmp)
}

/// The fixed rules block of the consult prompt.
pub const CONSULT_RULES: &str = "\
You decide how to unblock one story. Choose exactly one action.\n\
- grant: only for a permission blocker. You may grant writable access to tool-cache directories only (for example ~/.konan, ~/.gradle caches, $TMPDIR/build). \
You never grant secrets, shell config, Mezkaa or engine settings, or anything outside the home and temp directories; such a request is refused.\n\
- repair: give the worker one short, specific instruction. A repair is one round, so say exactly what to fix. Hooks are never removed or bypassed.\n\
- A repair must keep the story's requirements and the decisions already made for it. If the blocker can only be cleared by breaking one of them, park and say which.\n\
- park: only for a real reason. Its `why` must say why nothing else was feasible.\n\
JSON shape: {\"action\": \"grant\"|\"repair\"|\"park\", \"grants\": [{\"kind\": \"writable\", \"path\": \"~/.konan\"}], \"instruction\": \"...\", \"why\": \"...\"}\n\
Answer with one JSON object in a ```json block.";

pub fn build_consult_prompt(story: &ParsedStory, blocker: &Blocker, attempts: &[String],
    rulings: &[String], rules: &str) -> String {
    let mut p = format!(
        "Story {} - {}\n\nBlocker ({}) at step {:?}:\n{}\n\n",
        story.frontmatter.id,
        story.frontmatter.title,
        kind_name(&blocker.kind),
        blocker.step,
        blocker.detail
    );
    p.push_str(&format!("## Story\n{}\n\n", story.body));
    if attempts.is_empty() {
        p.push_str("Earlier attempts: none.\n\n");
    } else {
        p.push_str("Earlier attempts:\n");
        for a in attempts {
            p.push_str(&format!("- {a}\n"));
        }
        p.push('\n');
    }
    p.push_str(&crate::decision::rulings_section(rulings, crate::decision::RulingsFor::Orchestrator));
    p.push_str(rules);
    p
}

pub fn repair_prompt(instruction: &str, blocker: &Blocker) -> String {
    let first = blocker.detail.lines().next().unwrap_or("");
    format!(
        "Pause the story. First fix this: {instruction} (it stopped because: {first}). Fix only that, then continue the story from where it stopped."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn home() -> PathBuf { PathBuf::from("/Users/tester") }
    fn tmp() -> PathBuf { PathBuf::from("/var/folders/ab/T") }
    fn blocker(kind: BlockerKind) -> Blocker {
        let detail = "permission denied".to_string();
        Blocker { signature: signature(&kind, &detail), kind, step: Step::Author, detail, completed: false }
    }

    #[test]
    fn refused_paths_reads_each_refusal_line_shape() {
        let p = |s: &str| refused_paths(s);
        assert_eq!(p("open /Users/t/Library/Caches/go-build/ab/abc-d: operation not permitted (in: go test ./...)"),
            vec![PathBuf::from("/Users/t/Library/Caches/go-build/ab/abc-d")]);
        assert_eq!(p("mkdir /Users/t/Library/Caches/lumen-dogfood: operation not permitted"),
            vec![PathBuf::from("/Users/t/Library/Caches/lumen-dogfood")]);
        assert_eq!(p("cache_test.go:13: mkdir /Users/t/Library/Caches/lumen-dogfood: operation not permitted (in: go test ./internal/...)"),
            vec![PathBuf::from("/Users/t/Library/Caches/lumen-dogfood")]);
        assert_eq!(p("touch: /Users/t/.konan/x: Operation not permitted (in: touch ~/.konan/x)"),
            vec![PathBuf::from("/Users/t/.konan/x")]);
        assert_eq!(p("zsh:1: operation not permitted: /Users/t/.ssh/config (in: cat > ~/.ssh/config <<EOF …)"),
            vec![PathBuf::from("/Users/t/.ssh/config")]);
        assert_eq!(p("touch: /Users/t/.konan/y: Read-only file system"), vec![PathBuf::from("/Users/t/.konan/y")]);
        assert_eq!(p("OSError: [Errno 30] Read-only file system: '/Users/t/.cache2/z.db' (in: python3 x.py)"),
            vec![PathBuf::from("/Users/t/.cache2/z.db")]);
        assert_eq!(p("cp: cannot create regular file \"/Users/t/.konan/w\": Read-only file system"),
            vec![PathBuf::from("/Users/t/.konan/w")]);
        // The command after `(in:` is not the refusal: its paths are not read.
        assert!(p("open .gocache/x: operation not permitted (in: cp /a/b /c/d)").is_empty());
        assert!(p("operation not permitted").is_empty());
    }

    #[test]
    fn grantable_refusals_need_a_grantable_path_not_already_writable() {
        let (h, t) = (home(), tmp());
        let worktree = h.join("CodeHub/p/.mezkaa/wt/story-S1");
        let writable = vec![worktree.clone(), h.join(".gradle"), h.join("Library/Caches/go-build"), t.clone()];
        let line = |path: &str| format!("open {path}: operation not permitted (in: go test ./...)");
        let found = |l: String, w: &[PathBuf]| grantable_refusals(&[l], w, &[], &h, &t);

        let dogfood = "/Users/tester/Library/Caches/lumen-dogfood/x.json";
        assert_eq!(found(line(dogfood), &writable), vec![(line(dogfood), PathBuf::from(dogfood))]);
        // Not grantable: secrets, and anything outside home and temp.
        assert!(found(line("/Users/tester/.ssh/config"), &writable).is_empty());
        assert!(found(line("/etc/hosts"), &writable).is_empty());
        // Already writable for the run: the worktree, $TMPDIR, a default cache.
        assert!(found(line(&format!("{}/go.sum", worktree.display())), &writable).is_empty());
        assert!(found(line("/var/folders/ab/T/go-build123/x"), &writable).is_empty());
        assert!(found(line("/private/var/folders/ab/T/go-build123/x"), &writable).is_empty());
        assert!(found(line("/Users/tester/Library/Caches/go-build/ab/abc-d"), &writable).is_empty());
        // A worktree under a grantable dot-dir is still already writable.
        let dot_wt = h.join(".work/s1");
        assert!(found(line("/Users/tester/.work/s1/x"), &[dot_wt]).is_empty());
        // Already granted to the story (`story.grants` is in the run's writable roots).
        let granted = [writable.clone(), vec![h.join("Library/Caches/lumen-dogfood")]].concat();
        assert!(found(line(dogfood), &granted).is_empty());
        // Case-insensitive, like `grantable_writable`.
        assert!(found(line("/Users/tester/library/caches/GO-BUILD/x"), &writable).is_empty());
        // An ancestor that is grantable makes the refusal grantable.
        let konan_bin = "/Users/tester/.konan/bin/tool";
        assert!(grantable_writable(konan_bin, &h, &t).is_err());
        assert_eq!(found(line(konan_bin), &writable).len(), 1);
        // One entry per refusal line, in order; a line with no grantable path is skipped.
        let lines = vec![line("/Users/tester/.ssh/x"), line(dogfood), line("/Users/tester/.konan/y")];
        let got = grantable_refusals(&lines, &writable, &[], &h, &t);
        assert_eq!(got.iter().map(|g| g.0.clone()).collect::<Vec<_>>(), vec![lines[1].clone(), lines[2].clone()]);
    }

    #[test]
    fn grantable_refuses_secrets_shell_files_ancestors_and_traversal() {
        for bad in [
            "~", "~/.ssh/x", "~/.zshrc", "~/.config", "~/.config/gh", "~/Documents/x",
            "/usr/local/bin", "~/.gradle/../.ssh", "relative/dir", "~/Library/Keychains",
            "~/Library/Caches", "$TMPDIR", "~/.gradle/gradle.properties", "~/.docker/config.json",
        ] {
            assert!(grantable_writable(bad, &home(), &tmp()).is_err(), "{bad} should be refused");
        }
        for good in ["~/.konan", "~/.android/cache", "$TMPDIR/build", "~/Library/Caches/pip", "~/.gradle/caches"] {
            assert!(grantable_writable(good, &home(), &tmp()).is_ok(), "{good} should be allowed");
        }
        assert_eq!(grantable_writable("$TMPDIR/build", &home(), &tmp()).unwrap(), tmp().join("build"));
    }

    #[test]
    fn grantable_is_case_insensitive_and_closes_execute_later_paths() {
        for bad in [
            "~/.SSH", "~/.Claude", "~/.CONFIG/gh", "~/.Zshrc", "~/.GRADLE/gradle.properties",
            "~//Users/tester/.SSH", "/USERS/TESTER/.ssh", "~/LIBRARY/KEYCHAINS", "~/.AWS/x",
            "~/.mezkaa", "~/.zlogin", "~/.zlogout", "~/.bash_login", "~/.bash_logout",
            "~/.zsh_history", "~/.bash_history", "~/.rustup", "~/.rustup/toolchains",
            "~/.cargo/bin", "~/.npm-global/bin", "~/.cargo/BIN/x",
        ] {
            assert!(grantable_writable(bad, &home(), &tmp()).is_err(), "{bad} should be refused");
        }
        assert!(grantable_writable("~/.cargo/registry", &home(), &tmp()).is_ok());
        assert!(grantable_writable("~/library/caches/pip", &home(), &tmp()).is_ok());
        assert_eq!(grantable_writable("~/./.konan", &home(), &tmp()).unwrap(), home().join(".konan"));
    }

    #[test]
    fn toolchain_homes_are_never_grantable_except_cargos_download_caches() {
        // A grant there could reach a path run later (`~/.cargo/env`, a shim, a
        // shell plugin) without any `bin` component in it.
        for bad in [
            "~/.cargo", "~/.cargo/env", "~/.cargo/config.toml", "~/.nvm", "~/.nvm/versions/node",
            "~/.oh-my-zsh", "~/.oh-my-zsh/custom/plugins", "~/.sdkman", "~/.sdkman/candidates/java",
            "~/.bun", "~/.deno", "~/.volta", "~/.pyenv", "~/.pyenv/shims", "~/.rbenv", "~/.asdf", "~/.asdf/shims",
            "~/.NVM", "~/.Cargo/env",
        ] {
            assert!(grantable_writable(bad, &home(), &tmp()).is_err(), "{bad} should be refused");
        }
        for good in ["~/.cargo/registry", "~/.cargo/registry/cache", "~/.cargo/git", "~/.cargo/git/checkouts", "~/.konan", "~/.android/cache"] {
            assert!(grantable_writable(good, &home(), &tmp()).is_ok(), "{good} should be allowed");
        }
    }

    #[test]
    fn caps_and_dedupe_on_park_and_grants() {
        let b = blocker(BlockerKind::Permission);
        assert!(validate(&json!({"action": "park", "why": "x".repeat(2001)}), &b, &home(), &tmp()).is_err());
        let dup = json!({"action": "grant", "grants": [
            {"kind": "writable", "path": "~/.konan"}, {"kind": "writable", "path": "~/./.konan"},
            {"kind": "writable", "path": "~/.KONAN"}]});
        match validate(&dup, &b, &home(), &tmp()).unwrap() {
            Intervention::Grant { paths, .. } => assert_eq!(paths.len(), 1),
            other => panic!("{other:?}"),
        }
        let many: Vec<Value> = (0..6).map(|i| json!({"kind": "writable", "path": format!("~/.c{i}")})).collect();
        assert!(validate(&json!({"action": "grant", "grants": many}), &b, &home(), &tmp()).is_err());
    }

    #[test]
    fn signature_skips_blank_first_lines() {
        let a = signature(&BlockerKind::Stuck, "\nfoo bar failed");
        let b = signature(&BlockerKind::Stuck, "\nbaz qux failed");
        assert_ne!(a, b);
        assert_ne!(signature(&BlockerKind::Stuck, "123\nalpha broke"), signature(&BlockerKind::Stuck, "456\nbeta broke"));
        assert_ne!(signature(&BlockerKind::Stuck, "---"), signature(&BlockerKind::Stuck, "==="));
        assert!(!a.ends_with(": "));
    }

    #[test]
    fn grant_only_for_permission_blockers() {
        let j = json!({"action": "grant", "grants": [{"kind": "writable", "path": "~/.konan"}]});
        let ok = validate(&j, &blocker(BlockerKind::Permission), &home(), &tmp()).unwrap();
        assert_eq!(ok, Intervention::Grant { paths: vec![home().join(".konan")], note: String::new() });
        assert!(validate(&j, &blocker(BlockerKind::Stuck), &home(), &tmp()).is_err());
        let none = json!({"action": "grant", "grants": []});
        assert!(validate(&none, &blocker(BlockerKind::Permission), &home(), &tmp()).is_err());
        let bad_kind = json!({"action": "grant", "grants": [{"kind": "readable", "path": "~/.konan"}]});
        assert!(validate(&bad_kind, &blocker(BlockerKind::Permission), &home(), &tmp()).is_err());
        let secret = json!({"action": "grant", "grants": [{"kind": "writable", "path": "~/.ssh"}]});
        assert!(validate(&secret, &blocker(BlockerKind::Permission), &home(), &tmp()).is_err());
        assert!(validate(&json!({"action": "x"}), &blocker(BlockerKind::Permission), &home(), &tmp()).is_err());
    }

    #[test]
    fn empty_repair_or_park_reason_is_rejected() {
        let b = blocker(BlockerKind::Stuck);
        assert!(validate(&json!({"action": "repair", "instruction": "  "}), &b, &home(), &tmp()).is_err());
        assert!(validate(&json!({"action": "repair"}), &b, &home(), &tmp()).is_err());
        let long = "x".repeat(2001);
        assert!(validate(&json!({"action": "repair", "instruction": long}), &b, &home(), &tmp()).is_err());
        assert!(validate(&json!({"action": "park", "why": ""}), &b, &home(), &tmp()).is_err());
        assert_eq!(
            validate(&json!({"action": "repair", "instruction": "fix it"}), &b, &home(), &tmp()).unwrap(),
            Intervention::Repair { instruction: "fix it".into() }
        );
        let text = "ok:\n```json\n{\"action\": \"park\", \"why\": \"needs a human\"}\n```";
        assert_eq!(
            parse_and_validate(text, &b, &home(), &tmp()).unwrap(),
            Intervention::Park { why: "needs a human".into() }
        );
        assert!(parse_and_validate("no json", &b, &home(), &tmp()).is_err());
    }

    #[test]
    fn permission_signature_ignores_cache_hash_and_file_name() {
        let a = "sandbox blocked: open /Users/u/Library/Caches/go-build/e9/e9a1b2c3d4e5f60718-d: operation not permitted (in: go build ./...)";
        let b = "sandbox blocked: open /Users/u/Library/Caches/go-build/7c/7cfabc99887766aa-a: operation not permitted (in: go build ./...)";
        assert_eq!(signature(&BlockerKind::Permission, a), signature(&BlockerKind::Permission, b));
        let konan = "sandbox blocked: open /Users/u/.konan/dependencies/x.bin: operation not permitted (in: gradle build)";
        assert_ne!(signature(&BlockerKind::Permission, a), signature(&BlockerKind::Permission, konan));
        assert!(signature(&BlockerKind::Permission, a).contains("go-build"));
        // Other kinds keep the full text.
        assert_ne!(signature(&BlockerKind::Stuck, a), signature(&BlockerKind::Stuck, b));
    }

    #[test]
    fn signature_ignores_numbers_and_keys_checks_by_name() {
        let a = "build failed at line 12\ncheck `cargo test` failed\ncheck `npm run build` failed";
        let b = "build failed at line 99\ncheck `npm run build` failed\ncheck `cargo test` failed";
        assert_eq!(signature(&BlockerKind::ChecksStuck, a), signature(&BlockerKind::ChecksStuck, b));
        let c = "check `cargo test` failed";
        assert_ne!(signature(&BlockerKind::ChecksStuck, a), signature(&BlockerKind::ChecksStuck, c));
        assert_eq!(signature(&BlockerKind::MergeConflict, "anything 1"), "merge conflict");
        assert_eq!(
            signature(&BlockerKind::Stuck, "Error  on line 42\nmore"),
            signature(&BlockerKind::Stuck, "error on line 7")
        );
        assert!(signature(&BlockerKind::Stuck, &"a".repeat(500)).len() < 140);
    }

    #[test]
    fn prompts_carry_the_required_text() {
        let b = blocker(BlockerKind::Permission);
        let r = repair_prompt("create the dir", &b);
        assert_eq!(r, "Pause the story. First fix this: create the dir (it stopped because: permission denied). Fix only that, then continue the story from where it stopped.");
        let story = ParsedStory {
            frontmatter: crate::stories::Frontmatter { id: "S-1".into(), title: "Login".into(), ..Default::default() },
            body: String::new(), file: "S-1.md".into(), error: None,
        };
        let p = build_consult_prompt(&story, &b, &["tried X".into()], &[], CONSULT_RULES);
        assert!(p.contains("S-1") && p.contains("tried X") && p.contains("permission denied"));
        assert!(p.ends_with("Answer with one JSON object in a ```json block."));
    }

    #[test]
    fn consult_prompt_carries_the_story_text_the_rulings_and_the_keep_rule() {
        let b = blocker(BlockerKind::Permission);
        let story = ParsedStory {
            frontmatter: crate::stories::Frontmatter { id: "S-1".into(), title: "Login".into(), ..Default::default() },
            body: "Users sign in with a passcode.".into(), file: "S-1.md".into(), error: None,
        };
        let rulings = vec!["Q: x? → y (spec-derived)".to_string()];
        let p = build_consult_prompt(&story, &b, &[], &rulings, CONSULT_RULES);
        let (story_at, rulings_at, rules_at) = (
            p.find("## Story\n").expect("story text"),
            p.find("Decisions already made for this story (binding):").expect("rulings"),
            p.find("You decide how to unblock one story.").unwrap(),
        );
        assert!(p.contains(&story.body), "{p}");
        assert!(story_at < rulings_at && rulings_at < rules_at, "{p}");
        assert!(p.contains("- Q: x?\n  Decision: y\n"), "{p}");
        assert!(CONSULT_RULES.contains("- A repair must keep the story's requirements and the decisions already made for it. If the blocker can only be cleared by breaking one of them, park and say which.\n"));
        assert!(!build_consult_prompt(&story, &b, &[], &[], CONSULT_RULES).contains("Decisions already made"));
    }
}
