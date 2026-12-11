//! What a worker must be told about running a project's toolchain inside the
//! worker sandbox. It reads the disk only to look for a manifest, changes
//! nothing, and never touches the sandbox policy.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Prompt note appended when a component holds a Swift package.
pub const SWIFT_SANDBOX_NOTE: &str = "\n\n---\n\n## Swift in this sandbox\n\
Your shell commands run inside Mezkaa's sandbox, and SwiftPM cannot start its own sandbox inside it. \
Add `--disable-sandbox` to every `swift build`, `swift test`, `swift run` and `swift package` command, \
for example `swift test --disable-sandbox --package-path <dir>`. \
Without the flag the command fails with `sandbox-exec: sandbox_apply: Operation not permitted`. \
Leave the project's scripts and manifests as they are: do not add the flag to them. \
`xcodebuild` needs more than this flag, and UI tests cannot run in this sandbox; \
if a story needs either, say so in your final message and carry on with `swift build` and `swift test`.\n";

/// Prompt note for a worker on `agy` (Antigravity). The worker is shell-only (ruling R27: a
/// file tool's allow rule did not confine it to the worktree, while `agy`'s OS sandbox holds the
/// shell there), so it makes every change with shell commands; the sandbox also hides the
/// repository's `.git` (no commit) and has no network and no `$HOME`.
pub const AGY_SANDBOX_NOTE: &str = "\n\n---\n\n## Antigravity's sandbox\n\
You have no file-editing tool: make every change with shell commands. \
Create or overwrite a file with `cat > path <<'EOF'`, then its lines, then `EOF`. \
Edit a file in place with `sed -i '' 's/old/new/' path`, `perl -pi -e 's/old/new/' path` or a short `python3` script. \
Check the result with `cat path`: `git` cannot read this worktree here. \
You cannot commit: leave your changes in the working tree and Mezkaa commits them. \
Your shell commands run with no network access and no reads or writes under the home folder. \
Dependency downloads and home caches (`~/.npm`, `~/.gradle`, `~/.cargo` and the like) fail here, so do not try them. \
Mezkaa runs the project's build and test checks itself after your run: write the code and leave the checks to it.\n";

const MAX_DEPTH: usize = 3;
const MAX_DIRS: usize = 500;
pub const SKIP_DIRS: &[&str] = &["build", "DerivedData", "node_modules", "Pods", "Carthage"];

/// Directories holding a `Package.swift`, relative to `root` (the root itself
/// is the empty path), in path order. Same walk and limits as
/// `has_swift_package`: three levels, `SKIP_DIRS`, 500 directories, no symlinks.
pub fn swift_package_dirs(root: &Path) -> Vec<PathBuf> {
    let mut found = walk_swift(root, false);
    found.sort();
    found
}

/// True when a `Package.swift` file sits at `root` or up to three levels below it.
pub fn has_swift_package(root: &Path) -> bool {
    !walk_swift(root, true).is_empty()
}

/// The one breadth-first walk behind both queries. `first_only` stops at the
/// first hit.
fn walk_swift(root: &Path, first_only: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));
    let mut visited = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        if visited >= MAX_DIRS {
            break;
        }
        visited += 1;
        if std::fs::symlink_metadata(dir.join("Package.swift"))
            .map(|m| m.is_file())
            .unwrap_or(false)
        {
            out.push(dir.strip_prefix(root).unwrap_or(Path::new("")).to_path_buf());
            if first_only {
                break;
            }
        }
        if depth >= MAX_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') || SKIP_DIRS.contains(&name) {
                continue;
            }
            queue.push_back((entry.path(), depth + 1));
        }
    }
    out
}

/// The Swift note when any root holds a Swift package, otherwise empty.
pub fn sandbox_notes(roots: &[&Path]) -> String {
    if roots.iter().any(|r| has_swift_package(r)) {
        SWIFT_SANDBOX_NOTE.to_string()
    } else {
        String::new()
    }
}

/// [`sandbox_notes`], plus the `agy` paragraph when the worker's `engine` is `agy`.
pub fn sandbox_notes_for(engine: &str, roots: &[&Path]) -> String {
    let mut notes = sandbox_notes(roots);
    if engine == "agy" {
        notes.push_str(AGY_SANDBOX_NOTE);
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mezkaa_toolchain_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_a_package_at_the_root_and_up_to_three_levels_down() {
        let r = tmp("depth");
        assert!(!has_swift_package(&r));
        std::fs::create_dir_all(r.join("a/b/c/d")).unwrap();
        std::fs::write(r.join("a/b/c/d/Package.swift"), "").unwrap();
        assert!(!has_swift_package(&r));
        std::fs::write(r.join("a/b/c/Package.swift"), "").unwrap();
        assert!(has_swift_package(&r));
        let top = tmp("root");
        std::fs::write(top.join("Package.swift"), "").unwrap();
        assert!(has_swift_package(&top));
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&top);
    }

    #[test]
    fn swift_package_dirs_lists_relative_dirs_in_path_order() {
        let r = tmp("dirs");
        std::fs::create_dir_all(r.join("a/b")).unwrap();
        std::fs::write(r.join("Package.swift"), "").unwrap();
        std::fs::write(r.join("a/b/Package.swift"), "").unwrap();
        assert_eq!(swift_package_dirs(&r), vec![PathBuf::from(""), PathBuf::from("a/b")]);
        let deep = tmp("dirs_deep");
        std::fs::create_dir_all(deep.join("a/b/c/d")).unwrap();
        std::fs::write(deep.join("a/b/c/d/Package.swift"), "").unwrap();
        assert!(swift_package_dirs(&deep).is_empty());
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&deep);
    }

    #[test]
    fn skips_hidden_and_build_output_folders() {
        for dir in [".build", ".mezkaa/wt/story-S1", "build", "DerivedData", "node_modules", "Pods", "Carthage"] {
            let r = tmp("skip");
            std::fs::create_dir_all(r.join(dir)).unwrap();
            std::fs::write(r.join(dir).join("Package.swift"), "").unwrap();
            assert!(!has_swift_package(&r), "{dir} must be skipped");
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn a_folder_named_package_swift_and_a_missing_root_are_not_packages() {
        let r = tmp("notfile");
        std::fs::create_dir_all(r.join("Package.swift")).unwrap();
        assert!(!has_swift_package(&r));
        assert!(!has_swift_package(&r.join("no-such-folder")));
        let _ = std::fs::remove_dir_all(&r);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinked_folders() {
        let r = tmp("symlink");
        let outside = tmp("symlink_target");
        std::fs::write(outside.join("Package.swift"), "").unwrap();
        std::os::unix::fs::symlink(&outside, r.join("linked")).unwrap();
        std::os::unix::fs::symlink(&r, r.join("loop")).unwrap();
        assert!(!has_swift_package(&r));
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn gives_up_after_500_folders() {
        let r = tmp("cap");
        // Breadth-first: the root and 600 first-level folders come before any
        // second-level folder, so the cap is hit before `d000/sub`.
        for i in 0..600 {
            std::fs::create_dir_all(r.join(format!("d{i:03}"))).unwrap();
        }
        std::fs::create_dir_all(r.join("d000/sub")).unwrap();
        std::fs::write(r.join("d000/sub/Package.swift"), "").unwrap();
        assert!(!has_swift_package(&r));
        let small = tmp("cap_small");
        std::fs::create_dir_all(small.join("d000/sub")).unwrap();
        std::fs::write(small.join("d000/sub/Package.swift"), "").unwrap();
        assert!(has_swift_package(&small));
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&small);
    }

    #[test]
    fn notes_are_added_once_when_any_root_is_swift() {
        let (plain, swift, swift2) = (tmp("n_plain"), tmp("n_swift"), tmp("n_swift2"));
        for s in [&swift, &swift2] {
            std::fs::write(s.join("Package.swift"), "").unwrap();
        }
        assert_eq!(sandbox_notes(&[]), "");
        assert_eq!(sandbox_notes(&[plain.as_path()]), "");
        assert_eq!(sandbox_notes(&[plain.as_path(), swift.as_path()]), SWIFT_SANDBOX_NOTE);
        assert_eq!(sandbox_notes(&[swift.as_path(), swift2.as_path()]), SWIFT_SANDBOX_NOTE);
        for d in [&plain, &swift, &swift2] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn the_note_names_the_flag_and_the_four_commands() {
        for want in ["--disable-sandbox", "`swift build`", "`swift test`", "`swift run`", "`swift package`", "sandbox_apply", "xcodebuild"] {
            assert!(SWIFT_SANDBOX_NOTE.contains(want), "{want}");
        }
        assert!(SWIFT_SANDBOX_NOTE.starts_with("\n\n---\n\n## Swift in this sandbox\n"));
    }

    #[test]
    fn agy_workers_get_the_antigravity_paragraph() {
        let plain = tmp("agy_plain");
        assert_eq!(sandbox_notes_for("claude", &[plain.as_path()]), "");
        assert_eq!(sandbox_notes_for("codex", &[plain.as_path()]), "");
        let note = sandbox_notes_for("agy", &[plain.as_path()]);
        assert_eq!(note, AGY_SANDBOX_NOTE);
        assert!(note.contains("no network") && note.contains("home"), "{note}");
        // A shell-only worker (ruling R27): every change through shell commands, no commit.
        for want in ["no file-editing tool", "shell commands", "cat > ", "<<'EOF'", "sed -i ''", "perl -pi -e", "python3", "`cat path`", "cannot commit", "Mezkaa commits"] {
            assert!(note.contains(want), "{want} missing from {note}");
        }
        // `git` cannot read the worktree under agy's sandbox (the component's `.git` is hidden).
        assert!(!note.contains("git diff") && !note.contains("git status"), "{note}");
        assert!(!note.contains("edit_file") && !note.contains("write_file"), "{note}");
        let swift = tmp("agy_swift");
        std::fs::write(swift.join("Package.swift"), "").unwrap();
        assert_eq!(sandbox_notes_for("agy", &[swift.as_path()]), format!("{SWIFT_SANDBOX_NOTE}{AGY_SANDBOX_NOTE}"));
    }
}
