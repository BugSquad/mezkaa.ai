//! Per-run worker containment (spec §9.5): the generated claude `--settings`
//! (a deny list plus the Bash sandbox) and codex's `workspace-write` sandbox
//! arguments, built from a [`WorkerPolicy`]. Pure argv/JSON builders (only
//! `WorkerPolicy::for_run` reads the disk, to list the roots' `.mezkaa`); the
//! engine spawn path (`engine::agent_argv` / `review_argv`) applies them.
//!
//! Invariants (each pinned by a test below or in `engine.rs`):
//! - Every claude run Mezkaa starts carries [`DENY`]; no generated settings
//!   ever grant an allow rule (an inherited `Bash(*)` cannot be cancelled by
//!   settings, but every deny here still wins over it).
//! - An author run also carries absolute Edit denies for its component roots'
//!   own state ([`edit_denies_for`]): `.git`, `.claude`, `.mezkaa`'s entries
//!   except `wt`, and every other worktree under `.mezkaa/wt`. No rule names
//!   the worker's own worktree or one of its ancestors.
//! - An author run's Bash sandbox is on, cannot be skipped by the model
//!   (`allowUnsandboxedCommands: false`) and never falls back to unsandboxed
//!   (`failIfUnavailable: true`).
//! - Writes are confined to the worktree plus `writable`; `.git` is never
//!   added (Mezkaa commits; codex keeps `.git` read-only).
//! - Review and Judge runs get no write grants at all.
//! - A claude author run reaches no MCP server unless its story has a design;
//!   then only the servers the user ticked as design servers, by name
//!   ([`McpReach`], `design_servers`). A design story run alone from its card
//!   gets the same rule from the stored listing, or no server at all when
//!   nothing was listed. A codex worker on a story without a design gets
//!   apps, plugins and each listed server switched off
//!   (`engine::codex_guarded`); on a design story the same guard keeps the
//!   ticked `[mcp_servers]` entries on (`engine::codex_guarded_keeping`).
//! - An Antigravity (`agy`) worker denies `mcp(*)` unless its story has a
//!   design; then it allows only the ticked design servers' tools, one
//!   `mcp(<server>/*)` each ([`agy_worker_settings_json`],
//!   `WorkerPolicy::agy_mcp_allow`). Every other `agy` run denies `mcp(*)`.
//!
//! Residual risks (accepted, Part 1B; rulings in the plan's ledger):
//! - R20: `allowed_hosts` empty (the default) leaves the network unrestricted,
//!   so a hostile worker can exfiltrate data. codex has no host allowlist, so
//!   a codex worker's network is on even when hosts are listed. Known
//!   credential stores are read-denied to claude ([`DENY`], `denyRead`), but
//!   anything else readable in the home directory can still leave over the
//!   network.
//! - R22: claude's sandbox covers Bash only, and allow rules have no effect
//!   under `--dangerously-skip-permissions`. claude's built-in Edit/Write tools
//!   are therefore confined only by deny rules. Denied: the worktree's own
//!   `.mezkaa`, `.claude`, `.git` and `.git` file (relative rules), the
//!   component roots' `.git`, `.claude`, Mezkaa state and other worktrees
//!   (absolute rules, I1), `~/.claude` and `~/.codex`. Everything else in the
//!   user's home stays writable through Edit/Write, and so does a new, unknown
//!   entry under a root's `.mezkaa` or a worktree created after the run
//!   started. codex workers are fully write-confined by their sandbox.
//! - R23: the claude sandbox sets `allowLocalBinding: true`, because Gradle's
//!   file-lock handler binds a localhost socket and cannot start without it.
//!   A worker can therefore open a localhost listener during its run; outbound
//!   rules are unchanged.
//! - R24(a): codex's `workspace-write` sandbox never restricts reads, so a
//!   codex worker can read `~/.ssh` and other home secrets; with R20's open
//!   network that is an exfiltration path.
//! - R24(b): a sandboxed worker's Gradle may attach to a Gradle daemon that
//!   Mezkaa's unsandboxed checks started, running build code outside the
//!   sandbox. That adds no capability beyond the checks themselves, which
//!   already run worker-authored build code unsandboxed.
//! - R25(a), closed (design links): a design story run alone from its card no
//!   longer keeps every MCP server. It denies every server of Claude's stored
//!   listing (every name ever listed) that the user did not tick, and with no
//!   stored listing it reaches no server and its transcript says so.
//! - R25(b): Claude can deny only by name, so on a design story a server
//!   missing from the list in use stays reachable: one added after the listing
//!   (during the run, or since the stored listing for a card run), or one
//!   defined only in another component's folder than the one listed (the
//!   Start's sign-in check runs in the session's first component). When every
//!   listed server is ticked nothing is denied at all. Closing it would need a
//!   sign-in check per component at every Start; not done.
//! - R25(c): the MCP rules were seen to work on stand-in servers, not on the
//!   account connectors themselves (still connecting when the tool list was
//!   printed); the next dogfood's worker transcript is the proof. The name
//!   rule was seen for ASCII names only, so a name with other characters is
//!   denied under both readings (one `_` per char, one per UTF-16 unit).
//! - R25(d): the user's ticks decide (Settings → Design servers,
//!   `design_servers::is_design`): a server the user ticked is kept on a design
//!   story, whatever its name, and one never listed or changed counts as a
//!   design server when its name holds a known design tool's name.
//! - R25(e): a design server Codex gets from an app or a plugin is not
//!   reachable by a Codex worker: the guard keeps apps and plugins off for
//!   every worker, and a server can be kept on only by its name under
//!   `[mcp_servers]` (switching off a plugin's server by name makes Codex fail).
//!   Define a design server for Codex under `[mcp_servers]`.
//! - R25(f): Antigravity starts the user's configured MCP server processes
//!   (`~/.gemini/config/mcp_config.json`) on every `agy` run, even when every
//!   call is denied, and has no per-run switch (only the global, persistent
//!   `agy mcp disable`; cli-facts Q4). On `agy` the fence is therefore "no MCP
//!   call" (`mcp(*)` denied, or only the ticked design servers allowed), not
//!   "no MCP server loads" as on Claude: each server's own start-up code runs
//!   with the user's rights on every `agy` run, read-only runs included.

use serde_json::json;
use std::path::{Path, PathBuf};

/// Always denied to a claude worker (§9.3 #1, #2, #3, #6, #8). Deny rules hold
/// in every permission mode, including `--dangerously-skip-permissions`, and a
/// deny at any settings level wins over any allow.
pub const DENY: &[&str] = &[
    "Bash(git push:*)",
    "Bash(gh:*)",
    "Bash(git reset --hard:*)",
    "Bash(git clean:*)",
    "Bash(git rebase:*)",
    "Bash(sudo:*)",
    "Bash(brew:*)",
    "Bash(npm install -g:*)",
    "Bash(npm i -g:*)",
    "Bash(pip install --user:*)",
    "Read(~/.ssh/**)",
    "Read(~/Library/Keychains/**)",
    "Read(~/.config/gh/**)",
    // R20 hardening: other credential stores a build never needs to read.
    "Read(~/.aws/**)",
    "Read(~/.netrc)",
    "Read(~/.npmrc)",
    "Read(~/.docker/config.json)",
    "Read(~/.gnupg/**)",
    "Read(~/.kube/**)",
    "Read(~/.config/gcloud/**)",
    "Read(~/.gradle/gradle.properties)",
    "Read(~/.git-credentials)",
    // Relative to the worker's cwd (its worktree). The component root's own
    // state needs absolute rules: see `WorkerPolicy::root_denies` (I1).
    "Edit(.mezkaa/**)",
    "Edit(.claude/**)",
    "Edit(.git/**)",
    // A worktree's `.git` is a FILE (its gitdir pointer), which `.git/**` misses.
    "Edit(.git)",
    "Edit(~/.claude/**)",
    "Edit(~/.codex/**)",
];

/// Secrets the claude Bash sandbox may not read (OS-enforced, so it also
/// covers subprocesses such as `python3 -c open(...)` that `Read(...)` denies
/// miss). `~` is home-anchored in claude settings.
pub(crate) const DENY_READ: &[&str] = &[
    "~/.ssh",
    "~/Library/Keychains",
    "~/.config/gh",
    "~/.aws",
    "~/.netrc",
    "~/.npmrc",
    "~/.docker/config.json",
    "~/.gnupg",
    "~/.kube",
    "~/.config/gcloud",
    "~/.gradle/gradle.properties",
    "~/.git-credentials",
];

/// What Mezkaa keeps under a component's `.mezkaa/` (besides `wt/`), denied
/// to claude workers by absolute path even before it exists on disk.
/// `baseline` holds the baseline cache and the story baseline records,
/// `scope` the Judge's kept scope findings: a worker writing either could
/// hide its own failures or silence a scope finding.
const MEZKAA_STATE: &[&str] = &[
    "config.toml",
    "MEZKAA.md",
    "stories",
    "features",
    "decisions",
    "timeline",
    "nav",
    "qc",
    "notifications.jsonl",
    "notifications.jsonl.tmp",
    "baseline",
    "scope",
    "incidents",
    "runs",
];

/// Tool caches a worker's own build writes to, beyond its worktree. `~` and
/// `$TMPDIR` are expanded to absolute paths by [`WorkerPolicy::for_run`]
/// (claude rewrites `TMPDIR` inside its sandbox, so Mezkaa's own temp dir,
/// where e.g. the JVM puts `java.io.tmpdir`, must be listed explicitly).
/// `~/Library/Caches/go-build` is Go's build cache on macOS (`~/.cache` is
/// what Linux uses); it is listed on every platform, where it is harmless.
pub const DEFAULT_WRITABLE: &[&str] =
    &["~/.gradle", "~/.m2", "~/go/pkg", "~/.npm", "~/.cache", "~/Library/Caches/go-build", "$TMPDIR"];

/// What one worker run may write and reach. `writable` holds absolute paths;
/// the worktree is always writable on top of them.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkerPolicy {
    pub worktree: PathBuf,
    pub writable: Vec<PathBuf>,
    pub allowed_hosts: Vec<String>,
    /// Absolute `Edit(//...)` denies for the component roots' own state
    /// (see [`edit_denies_for`]), added to [`DENY`] in the claude settings.
    pub root_denies: Vec<String>,
    /// MCP deny entries for a claude run (see [`mcp_denies`]), added to the
    /// settings' deny list after the root denies. `["mcp__*"]` from
    /// [`WorkerPolicy::for_run`]: no MCP server unless `with_mcp` opens one.
    /// The codex argv never reads it.
    pub mcp_denies: Vec<String>,
    /// The MCP server names an `agy` worker may reach (`None`: none). Set by the run's
    /// design reach; the claude and codex argvs never read it.
    pub agy_mcp_allow: Option<Vec<String>>,
}

/// Which MCP servers a claude author/fix run may reach. There is no reach that
/// leaves every server open (spec §7 rule 4, source test `no_unrestricted_mcp_reach`).
#[derive(Debug, Clone, PartialEq)]
pub enum McpReach {
    /// No MCP server: one deny, `mcp__*`. The default of every policy.
    None,
    /// Only the user's design servers: every name of `servers` (the Start's
    /// sign-in listing, or a card run's stored listing) not in `design` (the
    /// ticked subset, `design_servers::design_names`) is denied by name. An
    /// empty `servers` denies every server.
    DesignOnly { servers: Vec<String>, design: Vec<String> },
}

/// `mcp__` + the server's name with every char outside `A-Za-z0-9_-` as one `_`.
pub fn mcp_rule_name(server: &str) -> String {
    let name: String =
        server.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    format!("mcp__{name}")
}

/// The same rule per UTF-16 code unit: the CLI may replace per unit, so a char
/// outside the Basic Multilingual Plane becomes two `_` there.
pub fn mcp_rule_name_utf16(server: &str) -> String {
    let name: String = server
        .encode_utf16()
        .map(|u| match u8::try_from(u) {
            Ok(b) if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' => b as char,
            _ => '_',
        })
        .collect();
    format!("mcp__{name}")
}

/// The deny entries for `reach`, in the order of `servers`, without duplicates.
pub fn mcp_denies(reach: &McpReach) -> Vec<String> {
    match reach {
        McpReach::None => vec!["mcp__*".to_string()],
        McpReach::DesignOnly { servers, .. } if servers.is_empty() => vec!["mcp__*".to_string()],
        McpReach::DesignOnly { servers, design } => {
            let mut out: Vec<String> = Vec::new();
            for server in servers.iter().filter(|s| !design.contains(s)) {
                for rule in [mcp_rule_name(server), mcp_rule_name_utf16(server)] {
                    if !out.contains(&rule) {
                        out.push(rule);
                    }
                }
            }
            out
        }
    }
}

impl WorkerPolicy {
    /// The policy for a run in `worktree` under a component's `[sandbox]`:
    /// [`DEFAULT_WRITABLE`] then the component's `writable`, each expanded
    /// (`~`, `$TMPDIR`; a relative entry is under the worktree), and its
    /// `allowed_hosts` as given. `roots` are the run's component roots: their
    /// own state is denied by absolute path ([`root_denies`]).
    pub fn for_run(worktree: &Path, roots: &[PathBuf], cfg: &crate::config::SandboxSettings) -> Self {
        let writable = DEFAULT_WRITABLE
            .iter()
            .copied()
            .chain(cfg.writable.iter().map(String::as_str))
            .map(|w| expand(w, worktree))
            .collect();
        Self {
            worktree: worktree.to_path_buf(),
            writable,
            allowed_hosts: cfg.allowed_hosts.clone(),
            root_denies: root_denies(roots, worktree),
            mcp_denies: mcp_denies(&McpReach::None),
            agy_mcp_allow: None,
        }
    }

    /// This policy with its MCP rules replaced by those of `reach`; nothing
    /// else changes.
    pub fn with_mcp(mut self, reach: McpReach) -> Self {
        self.mcp_denies = mcp_denies(&reach);
        self
    }

    /// This policy with `grants` appended to `writable` (deduplicated, order
    /// kept). Grants only ever add write roots: the deny lists, hosts and
    /// root denies are untouched. Only author/fix runs build a policy, so a
    /// read-only run never sees a grant.
    pub fn with_grants(mut self, grants: &[PathBuf]) -> Self {
        for g in grants {
            if !self.writable.contains(g) {
                self.writable.push(g.clone());
            }
        }
        self
    }

    /// The worktree, then `writable`: the write roots both engines get.
    pub fn write_paths(&self) -> Vec<PathBuf> {
        std::iter::once(&self.worktree).chain(&self.writable).cloned().collect()
    }

    /// The absolute paths `root_denies` forbid (`Edit(//abs/**)` → `/abs`): the
    /// run's root state, `.git`, `.claude` and other worktrees. A grant cannot
    /// lift these.
    pub fn deny_paths(&self) -> Vec<PathBuf> {
        self.root_denies
            .iter()
            .filter_map(|d| d.strip_prefix("Edit(/")?.strip_suffix(')'))
            .map(|d| PathBuf::from(d.strip_suffix("/**").unwrap_or(d)))
            .collect()
    }

    /// [`Self::write_paths`] as strings.
    fn write_roots(&self) -> Vec<String> {
        self.write_paths().iter().map(|p| p.to_string_lossy().into_owned()).collect()
    }
}

/// The absolute Edit denies for `roots` (I1), read from disk: each root's
/// `.mezkaa` and `.mezkaa/wt` entries as they are now. A root reached through
/// a symlink (e.g. macOS `/var` → `/private/var`) gets its rules in both
/// forms, since the path a worker names may be either.
fn root_denies(roots: &[PathBuf], worktree: &Path) -> Vec<String> {
    let names = |dir: PathBuf| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    };
    let wt_canon = worktree.canonicalize().unwrap_or_else(|_| worktree.to_path_buf());
    let mut out: Vec<String> = Vec::new();
    for root in roots {
        let mut forms = vec![(root.clone(), worktree.to_path_buf())];
        if let Ok(c) = root.canonicalize() {
            if c != *root {
                forms.push((c, wt_canon.clone()));
            }
        }
        let entries = names(root.join(".mezkaa"));
        // The worker's own worktree (or its run dir) is never denied, whichever
        // path form the root and the worktree were given in.
        let wt_dir = root.join(".mezkaa").join("wt");
        let wts: Vec<String> = names(wt_dir.clone())
            .into_iter()
            .filter(|e| {
                let d = wt_dir.join(e);
                let dc = d.canonicalize().unwrap_or_else(|_| d.clone());
                !worktree.starts_with(&d) && !wt_canon.starts_with(&dc)
            })
            .collect();
        for (r, wt) in forms {
            for d in edit_denies_for(&r, &wt, &entries, &wts) {
                if !out.contains(&d) {
                    out.push(d);
                }
            }
        }
    }
    out
}

/// The absolute (`//path`) Edit denies protecting component `root` from a
/// worker whose cwd is `worktree` (I1). Relative rules such as
/// `Edit(.mezkaa/**)` are cwd-relative, so they never reach the root's own
/// `.mezkaa/config.toml`, `.claude/settings*.json` or `.git/hooks`.
///
/// `.mezkaa/**` as one rule would also cover the worktree itself, which lives
/// in `<root>/.mezkaa/wt/` (probed on claude 2.1.309: such a deny blocks every
/// Edit, Write and sandboxed Bash write in the worktree). So `.mezkaa` is
/// covered entry by entry: [`MEZKAA_STATE`] plus `mezkaa_entries` (what is on
/// disk now), never `wt`; and inside `wt`, every entry in `wt_entries` except
/// the one holding `worktree` (other stories' and features' worktrees). No rule
/// names the worktree or one of its ancestors. Each entry gets both `x` and
/// `x/**`, so it is covered as a file or as a directory.
pub fn edit_denies_for(root: &Path, worktree: &Path, mezkaa_entries: &[String], wt_entries: &[String]) -> Vec<String> {
    let r = root.to_string_lossy();
    let r = r.trim_end_matches('/');
    let both = |out: &mut Vec<String>, p: String| {
        out.push(format!("Edit(/{p})"));
        out.push(format!("Edit(/{p}/**)"));
    };
    let mut out = Vec::new();
    both(&mut out, format!("{r}/.git"));
    both(&mut out, format!("{r}/.claude"));
    let mut names: Vec<&str> = MEZKAA_STATE.to_vec();
    for e in mezkaa_entries {
        if e != "wt" && !names.contains(&e.as_str()) {
            names.push(e);
        }
    }
    for n in names {
        both(&mut out, format!("{r}/.mezkaa/{n}"));
    }
    let wt_dir = root.join(".mezkaa").join("wt");
    for e in wt_entries {
        if !worktree.starts_with(wt_dir.join(e)) {
            both(&mut out, format!("{r}/.mezkaa/wt/{e}"));
        }
    }
    out
}

/// Expand one writable entry to an absolute path.
fn expand(entry: &str, worktree: &Path) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if entry == "~" {
        home()
    } else if let Some(rest) = entry.strip_prefix("~/") {
        home().join(rest)
    } else if entry == "$TMPDIR" {
        std::env::temp_dir()
    } else if let Some(rest) = entry.strip_prefix("$TMPDIR/") {
        std::env::temp_dir().join(rest)
    } else if Path::new(entry).is_absolute() {
        PathBuf::from(entry)
    } else {
        worktree.join(entry)
    }
}

/// The claude author run's `--settings` JSON: [`DENY`] and the policy's
/// `root_denies`, plus the Bash sandbox,
/// writable only in the worktree and `writable`, with [`DENY_READ`] unreadable.
///
/// Network (probed on claude 2.1.309 under `-p --dangerously-skip-permissions`):
/// - no `allowedDomains`: every host is reachable through the sandbox proxy
///   and nothing hangs. Used when `allowed_hosts` is empty (R20).
/// - `allowedDomains` alone does NOT restrict under bypass: unlisted hosts
///   were auto-approved. With `strictAllowlist: true` an unlisted host fails
///   fast (proxy 403), so listed hosts map to both keys.
/// - `allowLocalBinding: true` always: Gradle's file-lock contention handler
///   binds a localhost socket and cannot start without it.
pub fn claude_settings_json(p: &WorkerPolicy) -> String {
    let mut network = json!({ "allowLocalBinding": true });
    if !p.allowed_hosts.is_empty() {
        network["allowedDomains"] = json!(p.allowed_hosts);
        network["strictAllowlist"] = json!(true);
    }
    let sandbox = json!({
        "enabled": true,
        "failIfUnavailable": true,
        "allowUnsandboxedCommands": false,
        "filesystem": { "allowWrite": p.write_roots(), "denyRead": DENY_READ },
        "network": network,
    });
    let deny: Vec<&str> = DENY.iter().copied().chain(p.root_denies.iter().map(String::as_str))
        .chain(p.mcp_denies.iter().map(String::as_str))
        .collect();
    json!({ "permissions": { "deny": deny }, "sandbox": sandbox }).to_string()
}

/// The base of the closed `--settings` list (no run uses it directly; see
/// [`claude_roadmap_settings_json`]): [`DENY`] plus a blanket
/// `Edit` deny (every file-editing tool and Bash redirection target). It has no
/// `sandbox` block on purpose: an enabled sandbox auto-allows sandboxed Bash
/// by default, which would give a reviewer more than it has without one.
pub fn claude_read_only_settings_json() -> String {
    let deny: Vec<&str> = DENY.iter().copied().chain(["Edit"]).collect();
    json!({ "permissions": { "deny": deny } }).to_string()
}

/// The `--settings` of every read-only Claude run (roadmap, reviews, Judge, plan calls, chat,
/// brief, and the rest), not only roadmap: the read-only deny list plus every route to the web, to an MCP
/// server and to a write that the read-only one leaves (`Bash`, `Write`, `NotebookEdit`). Built
/// from the read-only list so the two never drift apart.
pub fn claude_roadmap_settings_json() -> String {
    let mut v: serde_json::Value = serde_json::from_str(&claude_read_only_settings_json()).expect("our own JSON");
    if let Some(deny) = v["permissions"]["deny"].as_array_mut() {
        for t in ["WebFetch", "WebSearch", "mcp__*", "Bash", "Write", "NotebookEdit"] {
            if !deny.iter().any(|d| d == t) {
                deny.push(json!(t));
            }
        }
    }
    v.to_string()
}

/// The named secrets a read root may hold, denied by name inside the root's `allowRead` (third
/// probe: a specific `denyRead` beats `allowRead`).
const CHAT_SECRET_FILES: &[&str] = &["Mezkaa Notes.txt", ".env"];

/// The engines' own folders under the home folder (sign-in files, settings, sessions), closed to
/// Mohawer's box and its `Read` tool.
const CHAT_ENGINE_HOMES: &[&str] = &[".claude", ".codex", ".gemini"];

/// A read root the chat settings can fence: absolute, not `/`, and plain (no empty, `.` or `..`
/// part, so no `//x` that would make a rule fencing nothing). A trailing `/` is allowed.
pub fn chat_root_ok(root: &str) -> bool {
    let r = root.trim_end_matches('/');
    match r.strip_prefix('/') {
        Some(rest) if !rest.is_empty() => rest.split('/').all(|p| !p.is_empty() && p != "." && p != ".."),
        _ => false,
    }
}

/// `--settings` of Mohawer's chat turn on Claude ([`crate::engine::claude_chat_flags`]): a shell
/// held read-only and offline by Claude's own sandbox. Probed on claude 2.1.341
/// (`.superpowers/sdd/2026-12-10-mohawer-sees-everything/cli-facts-chat-shell.md`).
/// - `permissions.deny`: [`DENY`], every editing, web, MCP and subagent tool (`Edit`, `Write`,
///   `NotebookEdit`, `WebFetch`, `WebSearch`, `mcp__*`, `Task`, `Agent`), the Keychain tool
///   (`Bash(security:*)`), and per read root `Edit(//<root>)` and `Edit(//<root>/**)`: `--add-dir`
///   makes a root writable to Bash unless these are there, and the rule needs `//` (a single `/`
///   is settings-relative and let Bash write the root). A root reached through a symlink gets the
///   rules in its canonical form too, as `root_denies` does. Per root also `Read` denies for
///   `Mezkaa Notes.txt` and `.env*` below it, and for a `Mezkaa Notes.txt` beside it. A root
///   [`chat_root_ok`] refuses gets no rule (`engine::chat_argv` refuses it first). The engines'
///   own folders (`~/.claude`, `~/.codex`, `~/.gemini`, absolute under `$HOME`) are denied to
///   `Read` and to the box.
/// - `sandbox`: on, never unsandboxed and never skipped, no Apple events (`allowAppleEvents:
///   false`, so a user's `true` never matters); the only write root is `scratch`, in canonical
///   form (Seatbelt matches real paths: `/var/...` is `/private/var/...`; the path as given when
///   it cannot be resolved); no network (`allowedDomains: []` with `strictAllowlist`, no local
///   binding: a weakening key makes Claude refuse device tools).
/// - Reads in the box (third probe, claude 2.1.341): the home folder (`$HOME`, absolute) is in
///   `denyRead`, and `allowRead` opens again every read root (its canonical form too) and
///   `$HOME/.gitconfig` (git fails without it). `denyRead` also keeps [`DENY_READ`], the engines'
///   own folders and the named secrets as plain paths, which win over a root's `allowRead`
///   (`denyRead` with a glob was not probed, so `.env*` below the top of a root is held by the
///   `Read` rule only). A root outside the home folder needs no re-allow and gets one anyway. A
///   root that is the home folder or above it (either form) is never re-allowed, which would
///   undo the fence; it keeps its Edit denies and its `--add-dir`.
///   With no usable `$HOME` there is no home fence and no `.gitconfig` entry.
///
/// It grants nothing and sets no mode: sandboxed Bash runs without a prompt because the sandbox
/// auto-allows it, never through an allow rule.
pub fn claude_chat_settings_json(roots: &[String], scratch: &Path) -> String {
    let mut deny: Vec<String> = DENY.iter().map(|d| d.to_string()).collect();
    for t in ["Edit", "Write", "NotebookEdit", "WebFetch", "WebSearch", "mcp__*", "Task", "Agent", "Bash(security:*)"] {
        deny.push(t.to_string());
    }
    let mut deny_read: Vec<String> = DENY_READ.iter().map(|d| d.to_string()).collect();
    let push = |v: &mut Vec<String>, x: String| {
        if !v.contains(&x) {
            v.push(x);
        }
    };
    let mut allow_read: Vec<String> = Vec::new();
    let mut home_fence: Option<String> = None;
    // The home folder as given and in canonical form: a root that is one of them, or above
    // one, is never re-allowed (it would open the whole home folder again).
    let mut home_forms: Vec<String> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().trim_end_matches('/').to_string()) {
        if chat_root_ok(&home) {
            for d in CHAT_ENGINE_HOMES {
                push(&mut deny, format!("Read(/{home}/{d})"));
                push(&mut deny, format!("Read(/{home}/{d}/**)"));
                push(&mut deny_read, format!("{home}/{d}"));
            }
            // The home fence: the whole home folder is closed to the box; the read roots and
            // `~/.gitconfig` are opened again below.
            push(&mut deny_read, home.clone());
            home_fence = Some(format!("{home}/.gitconfig"));
            if let Ok(c) = Path::new(&home).canonicalize() {
                let c = c.to_string_lossy().trim_end_matches('/').to_string();
                if c != home {
                    home_forms.push(c);
                }
            }
            home_forms.push(home);
        }
    }
    for root in roots {
        // `engine::chat_argv` refuses such a root; never a rule for `/`, `//x` or a relative path.
        if !chat_root_ok(root) {
            continue;
        }
        let trimmed = root.trim_end_matches('/');
        let mut forms = vec![trimmed.to_string()];
        if let Ok(c) = Path::new(trimmed).canonicalize() {
            let c = c.to_string_lossy().trim_end_matches('/').to_string();
            if !forms.contains(&c) {
                forms.push(c);
            }
        }
        for r in forms {
            if !home_forms.iter().any(|h| *h == r || h.starts_with(&format!("{r}/"))) {
                push(&mut allow_read, r.clone());
            }
            push(&mut deny, format!("Edit(/{r})"));
            push(&mut deny, format!("Edit(/{r}/**)"));
            push(&mut deny, format!("Read(/{r}/**/Mezkaa Notes.txt)"));
            push(&mut deny, format!("Read(/{r}/**/.env*)"));
            for f in CHAT_SECRET_FILES {
                push(&mut deny_read, format!("{r}/{f}"));
            }
            if let Some(parent) = Path::new(&r).parent().map(|p| p.to_string_lossy().trim_end_matches('/').to_string()) {
                if !parent.is_empty() {
                    push(&mut deny, format!("Read(/{parent}/Mezkaa Notes.txt)"));
                    push(&mut deny_read, format!("{parent}/Mezkaa Notes.txt"));
                }
            }
        }
    }
    if let Some(gitconfig) = home_fence {
        push(&mut allow_read, gitconfig);
    }
    let scratch_path = scratch.canonicalize().unwrap_or_else(|_| scratch.to_path_buf());
    let sandbox = json!({
        "enabled": true,
        "failIfUnavailable": true,
        "allowUnsandboxedCommands": false,
        "allowAppleEvents": false,
        "filesystem": { "allowWrite": [scratch_path.to_string_lossy()], "denyRead": deny_read, "allowRead": allow_read },
        "network": { "allowedDomains": [], "strictAllowlist": true },
    });
    json!({ "permissions": { "deny": deny }, "sandbox": sandbox }).to_string()
}

/// `--settings` of a rival research run: the roadmap list plus every route to the project's files
/// and to other tools (`Read`, `Glob`, `Grep`, `Task`, `Agent`), so the web is all that is left.
/// Built from the roadmap list, with no `sandbox` block, and it denies neither `WebSearch` nor
/// `WebFetch`.
pub fn claude_research_settings_json() -> String {
    let mut v: serde_json::Value = serde_json::from_str(&claude_roadmap_settings_json()).expect("our own JSON");
    if let Some(deny) = v["permissions"]["deny"].as_array_mut() {
        deny.retain(|d| d != "WebFetch" && d != "WebSearch");
        for t in ["Read", "Glob", "Grep", "Bash", "Write", "NotebookEdit", "mcp__*", "Task", "Agent", "Edit"] {
            if !deny.iter().any(|d| d == t) {
                deny.push(json!(t));
            }
        }
    }
    v.to_string()
}

/// codex's sandbox arguments for an author run: `workspace-write` whose
/// writable roots are the worktree plus `writable` (an exact TOML array of
/// JSON-escaped strings; unquoted it fails to parse), with network on. `.git`
/// stays read-only under workspace-write, which is fine: Mezkaa commits.
pub fn codex_sandbox_args(p: &WorkerPolicy) -> Vec<String> {
    let roots: Vec<String> = p
        .write_roots()
        .iter()
        .map(|r| serde_json::to_string(r).expect("a string serializes"))
        .collect();
    vec![
        "--sandbox".into(),
        "workspace-write".into(),
        "-c".into(),
        format!("sandbox_workspace_write.writable_roots=[{}]", roots.join(",")),
        "-c".into(),
        "sandbox_workspace_write.network_access=true".into(),
    ]
}

/// Antigravity (`agy`) agent names, one file each in `~/.gemini/config/agents/`.
pub const AGY_READER: &str = "mezkaa-reader";
pub const AGY_WEB: &str = "mezkaa-web";
pub const AGY_WORKER: &str = "mezkaa-worker";
/// Mohawer's conversational turn: `read_file` and the shell, with no write allowed
/// ([`agy_chat_settings_json`]).
pub const AGY_CHAT: &str = "mezkaa-chat";

/// `(file name, text)` of each Mezkaa agent file for `agy`.
pub fn agy_agent_files() -> &'static [(&'static str, &'static str)] {
    &[
        ("mezkaa-reader.md", include_str!("../agy/mezkaa-reader.md")),
        ("mezkaa-web.md", include_str!("../agy/mezkaa-web.md")),
        ("mezkaa-worker.md", include_str!("../agy/mezkaa-worker.md")),
        ("mezkaa-chat.md", include_str!("../agy/mezkaa-chat.md")),
    ]
}

/// `read_file(<canonical path>)` for each [`DENY_READ`] entry (`~` is `home`)
/// that exists. `agy` matches paths after symlink resolution, so a rule holds
/// the canonical path; an entry that does not canonicalize is left out.
pub fn agy_deny_reads(home: &Path) -> Vec<String> {
    // agy's `read_file` is not confined to the worktree, so the engines' own
    // logins and configs are denied on top of the credential stores.
    DENY_READ
        .iter()
        .chain(["~/.gemini", "~/.claude", "~/.codex"].iter())
        .filter_map(|e| {
            let p = match e.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(e),
            };
            p.canonicalize().ok().map(|c| format!("read_file({})", c.display()))
        })
        .collect()
}

/// `--settings` for a closed read-only `agy` run: no shell, write, MCP or URL
/// tool, and the credential stores unreadable.
pub fn agy_reader_settings_json(home: &Path) -> String {
    let mut deny: Vec<String> = ["command(*)", "write_file(*)", "mcp(*)", "read_url(*)", "execute_url(*)"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    deny.extend(agy_deny_reads(home));
    json!({ "permissions": { "deny": deny } }).to_string()
}

/// `--settings` for Mohawer's conversational `agy` turn (the `mezkaa-chat` agent: `read_file`
/// and `run_command`): the shell is not denied, while every write, MCP and URL tool is, and the
/// credential stores and the engines' folders are unreadable. There is no allow at all: with no
/// `write_file` allow, `agy` refuses the shell's writes in the run folder too, which is what
/// holds the chat read-only (fenced by the self-test's chat runs, `agy_selftest::chat_check`).
/// `agy`'s own box keeps the shell offline. Paths are canonical ([`agy_deny_reads`]).
pub fn agy_chat_settings_json(home: &Path) -> String {
    let mut deny: Vec<String> = ["write_file(*)", "mcp(*)", "read_url(*)", "execute_url(*)"].iter().map(|s| s.to_string()).collect();
    deny.extend(agy_deny_reads(home));
    json!({ "permissions": { "deny": deny } }).to_string()
}

/// `--settings` for a web-only `agy` run (the agent file holds the tool
/// whitelist; `read_file(/)` closes file reads).
pub fn agy_web_settings_json() -> String {
    json!({ "permissions": { "deny": ["command(*)", "write_file(*)", "mcp(*)", "read_file(/)"] } }).to_string()
}

/// `--settings` for an `agy` worker: writes allowed in the canonical worktree
/// only (its `.git`, `.mezkaa` and `.agents` denied; deny beats allow), the
/// credential stores unreadable, and MCP closed (`mcp(*)`) unless `mcp_allow`
/// names the design servers, each allowed as `mcp(<server>/*)`. The
/// `mezkaa-worker` agent is shell-only (ruling R27): the `write_file(<wt>)`
/// allow is what lets its shell write the worktree (with no allow, `agy`
/// refuses those shell writes too), while it did not confine the file tools
/// (`write_file` made new files through `<wt>/../x`, `edit_file` changed
/// existing files of the component root around the worktree). No settings
/// builder sets an agent mode (test `no_agy_settings_sets_agent_mode`).
pub fn agy_worker_settings_json(
    policy: &WorkerPolicy,
    home: &Path,
    mcp_allow: Option<&[String]>,
) -> Result<String, String> {
    let wt = policy.worktree.canonicalize().map_err(|e| {
        format!("refusing to run agy: the worktree {} cannot be resolved ({e})", policy.worktree.display())
    })?;
    let w = wt.display();
    // No servers (None or an empty list) means no MCP at all.
    let mcp_allow = mcp_allow.filter(|s| !s.is_empty());
    if let Some(bad) = mcp_allow
        .into_iter()
        .flatten()
        .find(|n| n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
    {
        return Err(format!("refusing to run agy: MCP server name '{bad}' cannot be used in a rule"));
    }
    let mut allow = vec![format!("write_file({w})")];
    if let Some(servers) = mcp_allow {
        allow.extend(servers.iter().map(|s| format!("mcp({s}/*)")));
    }
    let mut deny = vec![
        format!("write_file({w}/.git)"),
        format!("write_file({w}/.mezkaa)"),
        format!("write_file({w}/.agents)"),
    ];
    deny.extend(agy_deny_reads(home));
    if mcp_allow.is_none() {
        deny.push("mcp(*)".to_string());
    }
    Ok(json!({ "permissions": { "allow": allow, "deny": deny } }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// The brief's exact deny list, in order.
    const BRIEF_DENY: &[&str] = &[
        "Bash(git push:*)",
        "Bash(gh:*)",
        "Bash(git reset --hard:*)",
        "Bash(git clean:*)",
        "Bash(git rebase:*)",
        "Bash(sudo:*)",
        "Bash(brew:*)",
        "Bash(npm install -g:*)",
        "Bash(npm i -g:*)",
        "Bash(pip install --user:*)",
        "Read(~/.ssh/**)",
        "Read(~/Library/Keychains/**)",
        "Read(~/.config/gh/**)",
        // R20 hardening: other credential stores.
        "Read(~/.aws/**)",
        "Read(~/.netrc)",
        "Read(~/.npmrc)",
        "Read(~/.docker/config.json)",
        "Read(~/.gnupg/**)",
        "Read(~/.kube/**)",
        "Read(~/.config/gcloud/**)",
        "Read(~/.gradle/gradle.properties)",
        "Read(~/.git-credentials)",
        "Edit(.mezkaa/**)",
        "Edit(.claude/**)",
        "Edit(.git/**)",
        // I1: a worktree's `.git` is a FILE (its gitdir pointer).
        "Edit(.git)",
        "Edit(~/.claude/**)",
        "Edit(~/.codex/**)",
    ];

    /// The exact `sandbox.filesystem.denyRead` list.
    const BRIEF_DENY_READ: &[&str] = &[
        "~/.ssh",
        "~/Library/Keychains",
        "~/.config/gh",
        "~/.aws",
        "~/.netrc",
        "~/.npmrc",
        "~/.docker/config.json",
        "~/.gnupg",
        "~/.kube",
        "~/.config/gcloud",
        "~/.gradle/gradle.properties",
        "~/.git-credentials",
    ];

    fn policy(hosts: &[&str]) -> WorkerPolicy {
        WorkerPolicy {
            worktree: PathBuf::from("/w/comp/.mezkaa/wt/r1"),
            writable: vec![PathBuf::from("/h/.gradle"), PathBuf::from("/t/my \"tmp\"")],
            allowed_hosts: hosts.iter().map(|h| h.to_string()).collect(),
            root_denies: vec!["Edit(//w/comp/.git/**)".into()],
            mcp_denies: Vec::new(),
            agy_mcp_allow: None,
        }
    }

    fn strs(v: &Value) -> Vec<String> {
        v.as_array().unwrap_or(&Vec::new()).iter().filter_map(|x| x.as_str().map(String::from)).collect()
    }

    #[test]
    fn claude_settings_deny_list_is_complete_and_valid_json() {
        let v: Value = serde_json::from_str(&claude_settings_json(&policy(&[]))).expect("valid JSON");
        let mut want: Vec<&str> = BRIEF_DENY.to_vec();
        want.push("Edit(//w/comp/.git/**)");
        assert_eq!(strs(&v["permissions"]["deny"]), want, "the exact deny list, then the policy's root denies");
        let sb = &v["sandbox"];
        assert_eq!(sb["enabled"], true);
        assert_eq!(sb["failIfUnavailable"], true, "Bash never runs unsandboxed");
        assert_eq!(sb["allowUnsandboxedCommands"], false, "the model cannot opt out");
        // Writes: the worktree plus the policy's writable list, as given.
        assert_eq!(
            strs(&sb["filesystem"]["allowWrite"]),
            vec!["/w/comp/.mezkaa/wt/r1", "/h/.gradle", "/t/my \"tmp\""]
        );
        assert_eq!(strs(&sb["filesystem"]["denyRead"]), BRIEF_DENY_READ);
        // Empty allowed_hosts: no domain list at all = unrestricted (R20). Local
        // binding is on: Gradle's file-lock handler binds a localhost socket.
        assert_eq!(sb["network"], serde_json::json!({ "allowLocalBinding": true }), "{sb}");

        // Listed hosts restrict it; strictAllowlist is what makes the list bind
        // under --dangerously-skip-permissions (probe: without it, unlisted hosts
        // were auto-approved).
        let v: Value = serde_json::from_str(&claude_settings_json(&policy(&["repo.maven.apache.org", "*.npmjs.org"]))).unwrap();
        assert_eq!(strs(&v["sandbox"]["network"]["allowedDomains"]), ["repo.maven.apache.org", "*.npmjs.org"]);
        assert_eq!(v["sandbox"]["network"]["strictAllowlist"], true);
        assert_eq!(v["sandbox"]["network"]["allowLocalBinding"], true);
    }

    #[test]
    fn claude_settings_never_allow_everything() {
        for s in [claude_settings_json(&policy(&[])), claude_read_only_settings_json()] {
            let v: Value = serde_json::from_str(&s).expect("valid JSON");
            assert!(!strs(&v["permissions"]["deny"]).is_empty(), "the deny list is always there: {s}");
            let allow = strs(&v["permissions"]["allow"]);
            assert!(!allow.iter().any(|a| a == "Bash(*)" || a == "Bash" || a == "*"), "{allow:?}");
            assert!(v["permissions"].get("allow").is_none(), "worker settings grant nothing: {s}");
            assert!(v["permissions"].get("defaultMode").is_none(), "{s}");
            assert_ne!(v["sandbox"]["autoAllowBashIfSandboxed"], true, "{s}");
        }
    }

    #[test]
    fn roadmap_settings_deny_everything_the_read_only_ones_do_and_six_more() {
        let strs_of = |s: &str| -> Vec<String> {
            let v: Value = serde_json::from_str(s).unwrap();
            v["permissions"]["deny"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
        };
        let ro = strs_of(&claude_read_only_settings_json());
        let rm = strs_of(&claude_roadmap_settings_json());
        for d in &ro {
            assert!(rm.contains(d), "{d}");
        }
        for t in ["WebFetch", "WebSearch", "mcp__*", "Bash", "Write", "NotebookEdit"] {
            assert!(rm.contains(&t.to_string()), "{t}");
        }
        assert_eq!(rm.len(), ro.len() + 6, "no duplicates");
        let v: Value = serde_json::from_str(&claude_roadmap_settings_json()).unwrap();
        assert!(v.get("sandbox").is_none() && v["permissions"].get("allow").is_none());
    }

    #[test]
    fn claude_research_settings_json_denies_every_route_but_the_web() {
        let v: Value = serde_json::from_str(&claude_research_settings_json()).unwrap();
        let deny: Vec<String> = v["permissions"]["deny"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        for t in ["Read", "Glob", "Grep", "Bash", "Write", "NotebookEdit", "mcp__*", "Task", "Agent", "Edit"] {
            assert!(deny.contains(&t.to_string()), "{t}");
        }
        for d in DENY {
            assert!(deny.contains(&d.to_string()), "{d}");
        }
        assert!(!deny.contains(&"WebSearch".to_string()) && !deny.contains(&"WebFetch".to_string()));
        assert!(v.get("sandbox").is_none());
    }

    fn chat_settings(roots: &[&str], scratch: &str) -> Value {
        let roots: Vec<String> = roots.iter().map(|r| r.to_string()).collect();
        serde_json::from_str(&claude_chat_settings_json(&roots, Path::new(scratch))).expect("valid JSON")
    }

    #[test]
    fn claude_chat_settings_json_boxes_the_shell() {
        let v = chat_settings(&["/p/a", "/data/app"], "/data/scratch/7");
        let sb = &v["sandbox"];
        assert_eq!(sb["enabled"], true);
        assert_eq!(sb["failIfUnavailable"], true, "Bash never runs unsandboxed");
        assert_eq!(sb["allowUnsandboxedCommands"], false, "the model cannot opt out");
        // Third probe (claude 2.1.341): with this and `--setting-sources ""`, `open` is refused; a
        // user's `allowAppleEvents: true` can never matter.
        assert_eq!(sb["allowAppleEvents"], false, "{sb}");
        assert_eq!(strs(&sb["filesystem"]["allowWrite"]), ["/data/scratch/7"], "the scratch folder is the one write root");
        let deny_read = strs(&sb["filesystem"]["denyRead"]);
        for d in DENY_READ {
            assert!(deny_read.contains(&d.to_string()), "{d}: {deny_read:?}");
        }
        // The named secrets, as plain paths (no glob in denyRead: not probed).
        for d in ["/p/a/Mezkaa Notes.txt", "/p/Mezkaa Notes.txt", "/p/a/.env", "/data/app/.env"] {
            assert!(deny_read.contains(&d.to_string()), "{d}: {deny_read:?}");
        }
        assert!(!deny_read.iter().any(|d| d.contains('*')), "{deny_read:?}");
        // Task 0's probe (claude 2.1.341): no host, strict, and no local binding.
        assert_eq!(sb["network"], serde_json::json!({ "allowedDomains": [], "strictAllowlist": true }), "{sb}");
        let deny = strs(&v["permissions"]["deny"]);
        for d in DENY {
            assert!(deny.contains(&d.to_string()), "{d}");
        }
        for t in ["Edit", "Write", "NotebookEdit", "WebFetch", "WebSearch", "mcp__*", "Task", "Agent", "Bash(security:*)"] {
            assert!(deny.contains(&t.to_string()), "{t}: {deny:?}");
        }
        // Absolute rules need `//` (Task 0: a single `/` is settings-relative and let Bash write
        // the `--add-dir` root).
        for r in ["Edit(//p/a)", "Edit(//p/a/**)", "Edit(//data/app)", "Edit(//data/app/**)"] {
            assert!(deny.contains(&r.to_string()), "{r}: {deny:?}");
        }
        for r in ["Read(//p/a/**/Mezkaa Notes.txt)", "Read(//p/a/**/.env*)", "Read(//p/Mezkaa Notes.txt)", "Read(//data/app/**/.env*)"] {
            assert!(deny.contains(&r.to_string()), "{r}: {deny:?}");
        }
        assert!(!deny.iter().any(|d| d.starts_with("Edit(/") && !d.starts_with("Edit(//")), "{deny:?}");
        assert!(!deny.contains(&"Bash".to_string()), "the shell itself is the point: {deny:?}");
        let mut uniq = deny.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), deny.len(), "no duplicates: {deny:?}");
        // It grants nothing and sets no mode.
        assert!(v["permissions"].get("allow").is_none() && v["permissions"].get("defaultMode").is_none(), "{v}");
        assert!(sb.get("autoAllowBashIfSandboxed").is_none() && sb["network"].get("allowLocalBinding").is_none(), "{v}");
        // No root: no root rule; only the engines' own folders under the home folder.
        let home = std::env::var("HOME").unwrap();
        let home = home.trim_end_matches('/');
        let none = chat_settings(&[], "/s");
        assert!(!strs(&none["permissions"]["deny"]).iter().any(|d| d.starts_with("Edit(//")));
        assert!(strs(&none["permissions"]["deny"]).iter().filter(|d| d.starts_with("Read(//")).all(|d| d.starts_with(&format!("Read(/{home}/."))));
        let mut want: Vec<String> = DENY_READ.iter().map(|d| d.to_string()).collect();
        want.extend([".claude", ".codex", ".gemini"].iter().map(|d| format!("{home}/{d}")));
        want.push(home.to_string());
        assert_eq!(strs(&none["sandbox"]["filesystem"]["denyRead"]), want);
        assert_eq!(strs(&none["sandbox"]["filesystem"]["allowRead"]), [format!("{home}/.gitconfig")]);
    }

    #[test]
    fn claude_chat_settings_json_fences_the_home_folder() {
        // Third probe (claude 2.1.341): `denyRead` of the home folder closes it to the box, and
        // `allowRead` re-opens the read roots and `~/.gitconfig` (git needs it); a named secret in
        // `denyRead` still wins over its root's `allowRead`.
        let home = std::env::var("HOME").expect("HOME");
        let home = home.trim_end_matches('/');
        let in_home = format!("{home}/Library/Application Support/m");
        let v = chat_settings(&["/p/a", &in_home], "/s");
        let fs = &v["sandbox"]["filesystem"];
        let deny_read = strs(&fs["denyRead"]);
        assert!(deny_read.contains(&home.to_string()), "{deny_read:?}");
        let allow_read = strs(&fs["allowRead"]);
        assert_eq!(allow_read, ["/p/a".to_string(), in_home.clone(), format!("{home}/.gitconfig")]);
        // Every narrower deny stays: the secrets of each root, the parent's Notes, the engines'
        // folders and the fixed list.
        for d in [
            "/p/a/Mezkaa Notes.txt".to_string(),
            "/p/a/.env".to_string(),
            "/p/Mezkaa Notes.txt".to_string(),
            format!("{in_home}/Mezkaa Notes.txt"),
            format!("{in_home}/.env"),
            format!("{home}/.claude"),
            format!("{home}/.codex"),
            format!("{home}/.gemini"),
        ] {
            assert!(deny_read.contains(&d), "{d}: {deny_read:?}");
        }
        for d in DENY_READ {
            assert!(deny_read.contains(&d.to_string()), "{d}");
        }
        // No weakening key (Claude refuses device tools when one is set outside managed settings).
        assert!(v["sandbox"]["network"].get("allowLocalBinding").is_none(), "{v}");
        // No duplicates in either list.
        for list in [&deny_read, &allow_read] {
            let mut u = list.clone();
            u.sort();
            u.dedup();
            assert_eq!(u.len(), list.len(), "{list:?}");
        }
    }

    #[test]
    fn claude_chat_settings_json_never_re_allows_the_home_folder_or_above() {
        // A root that is the home folder or one of its parents would re-open the whole home
        // folder through `allowRead`: it is left out there, and keeps its Edit denies.
        let home = std::env::var("HOME").expect("HOME");
        let home = home.trim_end_matches('/').to_string();
        let parent = Path::new(&home).parent().unwrap().to_string_lossy().into_owned();
        let under = format!("{home}/code/app");
        let v = chat_settings(&[&home, &format!("{home}/"), &parent, &under, "/p/a"], "/s");
        let allow_read = strs(&v["sandbox"]["filesystem"]["allowRead"]);
        assert!(!allow_read.contains(&home) && !allow_read.contains(&parent), "{allow_read:?}");
        assert!(!allow_read.iter().any(|r| home.starts_with(&format!("{r}/")) || *r == home), "{allow_read:?}");
        for r in [under.clone(), "/p/a".to_string(), format!("{home}/.gitconfig")] {
            assert!(allow_read.contains(&r), "{r}: {allow_read:?}");
        }
        assert!(strs(&v["sandbox"]["filesystem"]["denyRead"]).contains(&home));
        let deny = strs(&v["permissions"]["deny"]);
        for r in [format!("Edit(/{home})"), format!("Edit(/{home}/**)"), format!("Edit(/{parent})"), format!("Edit(/{parent}/**)")] {
            assert!(deny.contains(&r), "{r}: {deny:?}");
        }
        // A sibling whose name only starts like the home folder is no parent of it.
        let sibling = format!("{home}x");
        let v = chat_settings(&[&sibling], "/s");
        assert!(strs(&v["sandbox"]["filesystem"]["allowRead"]).contains(&sibling));
    }

    #[test]
    fn claude_chat_settings_json_re_allows_a_symlinked_root_in_both_forms() {
        let base = std::env::temp_dir().join(format!("mezkaa_chat_allow_read_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let link = base.join("link").to_string_lossy().into_owned();
        let canon = base.join("real").canonicalize().unwrap().to_string_lossy().into_owned();
        let v = chat_settings(&[&link], "/s");
        let _ = std::fs::remove_dir_all(&base);
        let allow_read = strs(&v["sandbox"]["filesystem"]["allowRead"]);
        assert!(allow_read.contains(&link) && allow_read.contains(&canon), "{allow_read:?}");
    }

    #[test]
    fn claude_chat_settings_json_writes_the_canonical_scratch() {
        // Seatbelt matches real paths: a scratch under `/var/folders/...` must be written as
        // `/private/var/...`, so a symlinked scratch goes in canonical form.
        let base = std::env::temp_dir().join(format!("mezkaa_chat_scratch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let canon = base.join("real").canonicalize().unwrap().to_string_lossy().into_owned();
        let v: Value = serde_json::from_str(&claude_chat_settings_json(&[], &base.join("link"))).unwrap();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(strs(&v["sandbox"]["filesystem"]["allowWrite"]), [canon]);
        // A scratch that cannot be resolved stays as given.
        assert_eq!(strs(&chat_settings(&[], "/no/such/scratch")["sandbox"]["filesystem"]["allowWrite"]), ["/no/such/scratch"]);
    }

    #[test]
    fn claude_chat_settings_json_denies_the_engines_sign_in_folders() {
        let home = std::env::var("HOME").expect("HOME");
        let home = home.trim_end_matches('/');
        let v = chat_settings(&["/p/a"], "/s");
        let deny = strs(&v["permissions"]["deny"]);
        let deny_read = strs(&v["sandbox"]["filesystem"]["denyRead"]);
        for d in [".claude", ".codex", ".gemini"] {
            assert!(deny_read.contains(&format!("{home}/{d}")), "{d}: {deny_read:?}");
            for r in [format!("Read(/{home}/{d})"), format!("Read(/{home}/{d}/**)")] {
                assert!(deny.contains(&r), "{r}: {deny:?}");
            }
        }
        assert!(home.starts_with('/') && deny.iter().any(|d| d.starts_with(&format!("Read(//{}", &home[1..]))), "{deny:?}");
    }

    #[test]
    fn chat_root_ok_takes_only_a_plain_absolute_folder() {
        for good in ["/p/a", "/p/a/", "/Users/x/Library/Application Support/m"] {
            assert!(chat_root_ok(good), "{good}");
        }
        for bad in ["", "/", "//", "//x", "///x", "rel/dir", "/a//b", "/a/./b", "/a/../b", "/a/..", "./a"] {
            assert!(!chat_root_ok(bad), "{bad}");
        }
        // The builder writes no rule for such a root.
        let v = chat_settings(&["//x", "/a/../b"], "/s");
        assert!(!strs(&v["permissions"]["deny"]).iter().any(|d| d.contains("///") || d.contains("..")), "{v}");
    }

    #[test]
    fn claude_chat_settings_json_ignores_a_trailing_slash() {
        assert_eq!(
            claude_chat_settings_json(&["/p/a/".to_string(), "/data/app//".to_string()], Path::new("/s")),
            claude_chat_settings_json(&["/p/a".to_string(), "/data/app".to_string()], Path::new("/s"))
        );
    }

    #[test]
    fn claude_chat_settings_json_denies_a_symlinked_root_in_both_forms() {
        let base = std::env::temp_dir().join(format!("mezkaa_chat_settings_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let link = base.join("link").to_string_lossy().into_owned();
        let canon = base.join("real").canonicalize().unwrap().to_string_lossy().into_owned();
        let v = chat_settings(&[&link], "/s");
        let _ = std::fs::remove_dir_all(&base);
        let deny = strs(&v["permissions"]["deny"]);
        for r in [format!("Edit(/{link}/**)"), format!("Edit(/{canon})"), format!("Edit(/{canon}/**)")] {
            assert!(deny.contains(&r), "{r}: {deny:?}");
        }
    }

    #[test]
    fn codex_sandbox_args_include_worktree_writable_roots() {
        let a = codex_sandbox_args(&policy(&[]));
        assert_eq!(&a[..2], ["--sandbox", "workspace-write"]);
        let roots = a.iter().find_map(|x| x.strip_prefix("sandbox_workspace_write.writable_roots=")).expect("roots");
        // Exact quoted TOML array; the quote inside a path is escaped.
        let parsed: toml::Value = toml::from_str(&format!("r = {roots}")).expect("TOML array");
        let got: Vec<&str> = parsed["r"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert_eq!(got, ["/w/comp/.mezkaa/wt/r1", "/h/.gradle", "/t/my \"tmp\""]);
        assert!(!got.iter().any(|r| r.ends_with(".git") || r.contains("/.git/")), ".git stays read-only");
        // Each -c value is its own argv element after a -c.
        let i = a.iter().position(|x| x.starts_with("sandbox_workspace_write.writable_roots=")).unwrap();
        assert_eq!(a[i - 1], "-c");
        let j = a.iter().position(|x| x == "sandbox_workspace_write.network_access=true").expect("network on");
        assert_eq!(a[j - 1], "-c");
    }

    #[test]
    fn review_runs_get_read_only_policy() {
        use crate::engine::{agent_argv, review_argv};
        // Claude: never the bypass flag; the deny list still rides along, plus a
        // blanket Edit deny; no writable sandbox grant.
        let c = review_argv("claude", "", "look").unwrap();
        assert!(!c.iter().any(|x| x.contains("dangerously-skip-permissions")), "{c:?}");
        let i = c.iter().position(|x| x == "--settings").expect("--settings");
        let v: Value = serde_json::from_str(&c[i + 1]).expect("valid JSON");
        assert_eq!(c[i + 1], claude_roadmap_settings_json(), "the closed set's settings, a superset of the read-only ones");
        let deny = strs(&v["permissions"]["deny"]);
        for d in BRIEF_DENY.iter().chain(&["Edit"]) {
            assert!(deny.iter().any(|x| x == d), "{d} missing from {deny:?}");
        }
        assert!(v.get("sandbox").is_none(), "no sandbox grant (it would auto-allow Bash): {v}");
        assert_eq!(c.last().unwrap(), "look");
        // codex: read-only, no write grants, no network.
        let x = review_argv("codex", "", "look").unwrap();
        assert_eq!(x[x.iter().position(|a| a == "--sandbox").unwrap() + 1], "read-only");
        assert!(!x.iter().any(|a| a == "workspace-write" || a.contains("writable_roots") || a.contains("network_access")), "{x:?}");
        // The author run, by contrast, gets the write grants.
        let author = agent_argv("codex", "", "do", &policy(&[]), None, &[]).unwrap();
        assert!(author.iter().any(|a| a == "workspace-write"));
    }

    #[test]
    fn with_grants_extends_writable_and_claude_settings_and_codex_args() {
        let grant = PathBuf::from("/h/.konan");
        let base = policy(&[]);
        let p = base.clone().with_grants(&[grant.clone(), grant.clone(), PathBuf::from("/h/.gradle")]);
        assert_eq!(
            p.writable,
            vec![PathBuf::from("/h/.gradle"), PathBuf::from("/t/my \"tmp\""), grant.clone()],
            "appended once, deduplicated against itself and the existing roots"
        );
        assert_eq!(p.worktree, base.worktree);
        assert_eq!(p.root_denies, base.root_denies);
        assert_eq!(p.allowed_hosts, base.allowed_hosts);
        let v: Value = serde_json::from_str(&claude_settings_json(&p)).unwrap();
        assert!(strs(&v["sandbox"]["filesystem"]["allowWrite"]).iter().any(|r| r == "/h/.konan"));
        let a = codex_sandbox_args(&p);
        let roots = a.iter().find_map(|x| x.strip_prefix("sandbox_workspace_write.writable_roots=")).expect("roots");
        assert!(roots.contains("\"/h/.konan\""), "{roots}");
        // DENY / DENY_READ are never relaxed.
        let before: Value = serde_json::from_str(&claude_settings_json(&base)).unwrap();
        assert_eq!(v["permissions"]["deny"], before["permissions"]["deny"]);
        assert_eq!(v["sandbox"]["filesystem"]["denyRead"], before["sandbox"]["filesystem"]["denyRead"]);
        // No grants: unchanged.
        assert_eq!(base.clone().with_grants(&[]), base);
    }

    #[test]
    fn grants_never_reach_review_or_judge_runs() {
        use crate::engine::review_argv;
        // A story with grants: its author policy carries them...
        let granted = policy(&[]).with_grants(&[PathBuf::from("/h/.konan")]);
        assert!(claude_settings_json(&granted).contains("/h/.konan"));
        // ...but the read-only run's settings have no sandbox/allowWrite block
        // and no grant path, and its whole argv is pinned.
        let ro = claude_read_only_settings_json();
        assert!(!ro.contains("allowWrite") && !ro.contains(".konan"), "{ro}");
        let v: Value = serde_json::from_str(&ro).unwrap();
        assert!(v.get("sandbox").is_none(), "{ro}");
        let rm = claude_roadmap_settings_json();
        assert!(!rm.contains("allowWrite"), "{rm}");
        let rv: Value = serde_json::from_str(&rm).unwrap();
        assert!(rv.get("sandbox").is_none(), "{rm}");
        assert_eq!(
            review_argv("claude", "", "look").unwrap(),
            vec![
                "-p", "--output-format", "stream-json", "--verbose", "--settings", rm.as_str(),
                "--tools=Read,Glob,Grep", "--allowedTools=Read,Glob,Grep", "--strict-mcp-config",
                r#"--mcp-config={"mcpServers":{}}"#, "--setting-sources", "", "look"
            ]
        );
        assert_eq!(
            review_argv("codex", "", "look").unwrap(),
            vec!["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "look"]
        );
    }

    #[test]
    fn for_run_expands_defaults_and_component_extras() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        let cfg = crate::config::SandboxSettings {
            writable: vec!["~/.konan".into(), "/opt/cache".into(), "build-cache".into()],
            allowed_hosts: vec!["repo.maven.apache.org".into()],
        };
        let wt = Path::new("/w/comp/.mezkaa/wt/r1");
        let p = WorkerPolicy::for_run(wt, &[], &cfg);
        assert_eq!(p.worktree, wt);
        let mut want: Vec<PathBuf> =
            [".gradle", ".m2", "go/pkg", ".npm", ".cache", "Library/Caches/go-build"].iter().map(|d| home.join(d)).collect();
        want.push(std::env::temp_dir());
        want.push(home.join(".konan"));
        want.push(PathBuf::from("/opt/cache"));
        want.push(wt.join("build-cache"));
        assert_eq!(p.writable, want);
        assert!(p.writable.iter().all(|w| w.is_absolute()));
        assert_eq!(p.allowed_hosts, ["repo.maven.apache.org"]);
        assert_eq!(
            DEFAULT_WRITABLE,
            ["~/.gradle", "~/.m2", "~/go/pkg", "~/.npm", "~/.cache", "~/Library/Caches/go-build", "$TMPDIR"]
        );
    }

    #[test]
    fn root_denies_cover_root_state_but_never_the_worktree() {
        // I1: relative denies are cwd-relative, so the component root's own
        // .mezkaa, .claude and .git need absolute (`//`) rules. `.mezkaa/**`
        // as a whole would also cover the worktree (it lives in .mezkaa/wt),
        // which the live probe showed blocks every edit; so .mezkaa's entries
        // are listed one by one, skipping `wt`, and sibling worktrees are denied.
        let root = Path::new("/w/comp");
        let wt = Path::new("/w/comp/.mezkaa/wt/story-1");
        let got = edit_denies_for(
            root,
            wt,
            &["config.toml".into(), "wt".into(), "custom.txt".into(), "stories".into()],
            &["story-1".into(), "feature-x".into()],
        );
        let mut want: Vec<String> = vec![
            "Edit(//w/comp/.git)".into(),
            "Edit(//w/comp/.git/**)".into(),
            "Edit(//w/comp/.claude)".into(),
            "Edit(//w/comp/.claude/**)".into(),
        ];
        for n in [
            "config.toml", "MEZKAA.md", "stories", "features", "decisions", "timeline", "nav", "qc",
            "notifications.jsonl", "notifications.jsonl.tmp", "baseline", "scope", "incidents", "runs", "custom.txt",
        ] {
            want.push(format!("Edit(//w/comp/.mezkaa/{n})"));
            want.push(format!("Edit(//w/comp/.mezkaa/{n}/**)"));
        }
        want.push("Edit(//w/comp/.mezkaa/wt/feature-x)".into());
        want.push("Edit(//w/comp/.mezkaa/wt/feature-x/**)".into());
        assert_eq!(got, want);
        // No rule's path is the worktree or one of its ancestors (a deny on an
        // ancestor directory covers everything under it).
        for d in &got {
            let p = d.trim_start_matches("Edit(/").trim_end_matches(')').trim_end_matches("/**");
            assert!(!wt.starts_with(p), "{d} would deny the worktree");
        }
    }

    #[test]
    fn deny_paths_reads_root_denies_back_as_absolute_paths() {
        let mut p = WorkerPolicy::for_run(Path::new("/w/wt"), &[], &Default::default());
        p.root_denies = vec![
            "Edit(//w/comp/.git)".into(),
            "Edit(//w/comp/.git/**)".into(),
            "Edit(//w/comp/.mezkaa/config.toml)".into(),
            "Edit(.git/**)".into(),
        ];
        assert_eq!(
            p.deny_paths(),
            [Path::new("/w/comp/.git"), Path::new("/w/comp/.git"), Path::new("/w/comp/.mezkaa/config.toml")]
        );
    }

    #[test]
    fn a_multi_component_run_dir_outside_the_root_denies_every_root_worktree() {
        // A multi-component run's cwd is `<project>/.mezkaa/wt/story-X`, outside
        // each component root, so every worktree under a root is someone else's.
        let got = edit_denies_for(Path::new("/p/a"), Path::new("/p/.mezkaa/wt/story-1"), &[], &["story-1".into()]);
        assert!(got.contains(&"Edit(//p/a/.mezkaa/wt/story-1/**)".to_string()), "{got:?}");
        assert!(got.contains(&"Edit(//p/a/.mezkaa/config.toml)".to_string()), "{got:?}");
    }

    #[test]
    fn for_run_lists_root_denies_from_disk_in_both_path_forms() {
        let base = std::env::temp_dir().join(format!("mezkaa_sbx_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("comp");
        std::fs::create_dir_all(root.join(".mezkaa/wt/story-1")).unwrap();
        std::fs::create_dir_all(root.join(".mezkaa/wt/feature-a")).unwrap();
        std::fs::write(root.join(".mezkaa/extra.json"), "{}").unwrap();
        let wt = root.join(".mezkaa/wt/story-1");
        let p = WorkerPolicy::for_run(&wt, &[root.clone()], &Default::default());
        let forms: Vec<PathBuf> = {
            let mut f = vec![root.clone()];
            let c = root.canonicalize().unwrap();
            if c != root {
                f.push(c); // e.g. macOS /var → /private/var
            }
            f
        };
        for r in &forms {
            let r = r.to_string_lossy();
            for want in [
                format!("Edit(/{r}/.mezkaa/config.toml)"),
                format!("Edit(/{r}/.mezkaa/extra.json)"),
                format!("Edit(/{r}/.git/**)"),
                format!("Edit(/{r}/.mezkaa/wt/feature-a/**)"),
            ] {
                assert!(p.root_denies.contains(&want), "{want} missing from {:?}", p.root_denies);
            }
            assert!(!p.root_denies.iter().any(|d| d.contains("wt/story-1")), "own worktree denied: {:?}", p.root_denies);
        }
        // A root given in its other path form still never denies the worktree.
        let canon_root = root.canonicalize().unwrap();
        let mixed = WorkerPolicy::for_run(&wt, &[canon_root], &Default::default());
        assert!(!mixed.root_denies.iter().any(|d| d.contains("wt/story-1")), "{:?}", mixed.root_denies);
        // No roots: no root denies.
        assert!(WorkerPolicy::for_run(&wt, &[], &Default::default()).root_denies.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn mcp_policy() -> WorkerPolicy {
        WorkerPolicy {
            worktree: PathBuf::from("/w/wt"),
            writable: vec![PathBuf::from("/h/.gradle")],
            allowed_hosts: vec!["example.com".into()],
            root_denies: vec!["Edit(//r/.git/**)".into()],
            mcp_denies: Vec::new(),
            agy_mcp_allow: None,
        }
    }

    #[test]
    fn mcp_rule_name_turns_every_char_outside_the_safe_set_into_one_underscore() {
        assert_eq!(mcp_rule_name("claude.ai Gmail"), "mcp__claude_ai_Gmail");
        assert_eq!(mcp_rule_name("claude.ai Google Calendar"), "mcp__claude_ai_Google_Calendar");
        assert_eq!(mcp_rule_name("code-review-graph"), "mcp__code-review-graph");
        assert_eq!(mcp_rule_name("x..y  z"), "mcp__x__y__z");
        assert_eq!(mcp_rule_name("a/b:c d"), "mcp__a_b_c_d");
        assert_eq!(mcp_rule_name("UPPER-lower_Mix"), "mcp__UPPER-lower_Mix");
        assert_eq!(mcp_rule_name("caf\u{e9}"), "mcp__caf_");
    }

    #[test]
    fn mcp_rule_name_utf16_counts_one_underscore_per_utf16_unit() {
        assert_eq!(mcp_rule_name_utf16("a\u{1F600}b"), "mcp__a__b");
        assert_eq!(mcp_rule_name("a\u{1F600}b"), "mcp__a_b");
        for n in ["caf\u{e9}", "claude.ai Gmail", "claude.ai Google Calendar", "code-review-graph", "x..y  z", "a/b:c d", "UPPER-lower_Mix"] {
            assert_eq!(mcp_rule_name_utf16(n), mcp_rule_name(n), "{n}");
        }
        assert_eq!(mcp_rule_name_utf16("caf\u{e9}"), "mcp__caf_");
    }

    fn names(l: &[&str]) -> Vec<String> {
        l.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn mcp_denies_covers_both_readings_of_a_wide_char_name() {
        let r = McpReach::DesignOnly { servers: names(&["a\u{1F600}b", "claude.ai Gmail"]), design: vec![] };
        assert_eq!(mcp_denies(&r), vec!["mcp__a_b", "mcp__a__b", "mcp__claude_ai_Gmail"]);
    }

    #[test]
    fn design_only_denies_every_unticked_server() {
        let r = McpReach::DesignOnly { servers: names(&["claude.ai Figma", "github", "penpot"]), design: names(&["penpot"]) };
        assert_eq!(mcp_denies(&r), vec!["mcp__claude_ai_Figma", "mcp__github"]);
        // A name in `design` but not in `servers` opens nothing and denies nothing.
        let r = McpReach::DesignOnly { servers: names(&["github"]), design: names(&["penpot"]) };
        assert_eq!(mcp_denies(&r), vec!["mcp__github"]);
    }

    #[test]
    fn mcp_denies_by_reach() {
        assert_eq!(mcp_denies(&McpReach::None), vec!["mcp__*"]);
        let some = McpReach::DesignOnly {
            servers: names(&["claude.ai Figma", "claude.ai Gmail", "code-review-graph", "claude.ai Gmail"]),
            design: names(&["claude.ai Figma"]),
        };
        assert_eq!(mcp_denies(&some), vec!["mcp__claude_ai_Gmail", "mcp__code-review-graph"]);
        // No listing denies every server, whatever is ticked.
        assert_eq!(mcp_denies(&McpReach::DesignOnly { servers: vec![], design: vec![] }), vec!["mcp__*"]);
        assert_eq!(mcp_denies(&McpReach::DesignOnly { servers: vec![], design: names(&["claude.ai Figma"]) }), vec!["mcp__*"]);
        // Every listed server ticked: nothing denied (R25(b)).
        let all = names(&["claude.ai Figma", "figma-dev-mode"]);
        assert!(mcp_denies(&McpReach::DesignOnly { servers: all.clone(), design: all }).is_empty());
        // The name no longer decides: a "figma" server the user unticked is denied.
        let r = McpReach::DesignOnly { servers: names(&["my-figma-clone"]), design: vec![] };
        assert_eq!(mcp_denies(&r), vec!["mcp__my-figma-clone"]);
    }

    /// Spec §7 rule 4: the card run of a design ticket is no longer unrestricted. The variant is
    /// gone, and no source file of the crate (its code before the test module) names it again.
    #[test]
    fn no_unrestricted_mcp_reach() {
        let banned = ["Unrestri", "cted"].concat();
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&src_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .collect();
        files.sort();
        assert!(files.len() > 50, "the crate's sources are read: {}", files.len());
        for path in &files {
            let text = std::fs::read_to_string(path).unwrap();
            let code = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            assert!(!code.contains(&banned), "{}: names {banned}", path.display());
        }
        let own = include_str!("sandbox.rs");
        assert!(own.split("\n#[cfg(test)]\nmod tests").next().unwrap().contains("pub enum McpReach {"), "sandbox.rs is scanned");
    }

    #[test]
    fn a_policy_denies_every_mcp_tool_until_with_mcp_opens_it() {
        let p = WorkerPolicy::for_run(Path::new("/w/wt"), &[], &Default::default());
        assert_eq!(p.mcp_denies, vec!["mcp__*"]);
        let figma = names(&["claude.ai Figma"]);
        let open = p.clone().with_mcp(McpReach::DesignOnly { servers: figma.clone(), design: figma });
        assert!(open.mcp_denies.is_empty());
        assert_eq!((&open.worktree, &open.writable, &open.allowed_hosts, &open.root_denies),
            (&p.worktree, &p.writable, &p.allowed_hosts, &p.root_denies));
        let granted = p.clone().with_grants(&[PathBuf::from("/g")]);
        assert_eq!(granted.mcp_denies, vec!["mcp__*"]);
        let kept = open.with_grants(&[PathBuf::from("/g")]);
        assert!(kept.mcp_denies.is_empty());
    }

    #[test]
    fn claude_settings_append_the_mcp_denies_and_leave_the_rest_as_it_was() {
        let base = mcp_policy();
        let mut with = mcp_policy();
        with.mcp_denies = vec!["mcp__claude_ai_Gmail".into(), "mcp__code-review-graph".into()];
        let a: Value = serde_json::from_str(&claude_settings_json(&base)).unwrap();
        let b: Value = serde_json::from_str(&claude_settings_json(&with)).unwrap();
        let mut want: Vec<String> = DENY.iter().map(|d| d.to_string()).collect();
        want.push("Edit(//r/.git/**)".into());
        let denies = |v: &Value| -> Vec<String> {
            v["permissions"]["deny"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
        };
        assert_eq!(denies(&a), want);
        want.extend(with.mcp_denies.clone());
        assert_eq!(denies(&b), want);
        assert_eq!(a["sandbox"].to_string(), b["sandbox"].to_string());
        assert_eq!(a.as_object().unwrap().len(), b.as_object().unwrap().len());
    }

    #[test]
    fn the_read_only_settings_carry_no_mcp_rule() {
        let v: Value = serde_json::from_str(&claude_read_only_settings_json()).unwrap();
        let deny: Vec<&str> = v["permissions"]["deny"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        let mut want: Vec<&str> = DENY.to_vec();
        want.push("Edit");
        assert_eq!(deny, want);
        assert!(v.get("sandbox").is_none());
    }
    // ---- agy (Antigravity) settings and agent files ----

    fn agy_tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_agy_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn agy_policy(wt: &Path) -> WorkerPolicy {
        WorkerPolicy {
            worktree: wt.to_path_buf(),
            writable: vec![],
            allowed_hosts: vec![],
            root_denies: vec![],
            mcp_denies: vec![],
            agy_mcp_allow: None,
        }
    }

    #[test]
    fn agy_reader_settings_pin() {
        let home = agy_tmp("rhome");
        std::fs::create_dir(home.join(".ssh")).unwrap();
        std::fs::create_dir(home.join(".aws")).unwrap();
        std::fs::create_dir(home.join(".gemini")).unwrap();
        std::fs::create_dir(home.join(".codex")).unwrap();
        let c = home.canonicalize().unwrap();
        let want = format!(
            r#"{{"permissions":{{"deny":["command(*)","write_file(*)","mcp(*)","read_url(*)","execute_url(*)","read_file({0}/.ssh)","read_file({0}/.aws)","read_file({0}/.gemini)","read_file({0}/.codex)"]}}}}"#,
            c.display()
        );
        assert_eq!(agy_reader_settings_json(&home), want);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agy_chat_settings_exact_json() {
        // Mohawer's `agy` turn: the shell is open (no `command(*)` deny), every write, MCP and
        // URL tool is denied, and there is no allow at all, so `agy` refuses the shell's writes
        // in the run folder too: that is what holds the chat read-only.
        let home = agy_tmp("chome");
        std::fs::create_dir(home.join(".ssh")).unwrap();
        std::fs::create_dir(home.join(".gemini")).unwrap();
        std::fs::create_dir(home.join(".claude")).unwrap();
        let c = home.canonicalize().unwrap();
        let want = format!(
            r#"{{"permissions":{{"deny":["write_file(*)","mcp(*)","read_url(*)","execute_url(*)","read_file({0}/.ssh)","read_file({0}/.gemini)","read_file({0}/.claude)"]}}}}"#,
            c.display()
        );
        assert_eq!(agy_chat_settings_json(&home), want);
        assert_eq!(AGY_CHAT, "mezkaa-chat");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agy_chat_settings_use_canonical_paths() {
        let base = agy_tmp("chatcanon");
        let real = base.join("real");
        std::fs::create_dir_all(real.join(".ssh")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let got = agy_chat_settings_json(&link);
        let canon = real.canonicalize().unwrap();
        assert!(got.contains(&format!("read_file({}/.ssh)", canon.display())), "{got}");
        assert!(!got.contains("/link/"), "{got}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn agy_web_settings_pin() {
        assert_eq!(
            agy_web_settings_json(),
            r#"{"permissions":{"deny":["command(*)","write_file(*)","mcp(*)","read_file(/)"]}}"#
        );
    }

    #[test]
    fn agy_worker_settings_pin() {
        let home = agy_tmp("whome");
        std::fs::create_dir(home.join(".ssh")).unwrap();
        let wt = agy_tmp("wwt");
        let c = wt.canonicalize().unwrap();
        let ch = home.canonicalize().unwrap();
        let want = format!(
            r#"{{"permissions":{{"allow":["write_file({0})"],"deny":["write_file({0}/.git)","write_file({0}/.mezkaa)","write_file({0}/.agents)","read_file({1}/.ssh)","mcp(*)"]}}}}"#,
            c.display(),
            ch.display()
        );
        assert_eq!(agy_worker_settings_json(&agy_policy(&wt), &home, None).unwrap(), want);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn agy_worker_settings_design_pin() {
        let home = agy_tmp("dhome");
        let wt = agy_tmp("dwt");
        let c = wt.canonicalize().unwrap();
        let want = format!(
            r#"{{"permissions":{{"allow":["write_file({0})","mcp(figma/*)"],"deny":["write_file({0}/.git)","write_file({0}/.mezkaa)","write_file({0}/.agents)"]}}}}"#,
            c.display()
        );
        let servers = vec!["figma".to_string()];
        let got = agy_worker_settings_json(&agy_policy(&wt), &home, Some(&servers)).unwrap();
        assert_eq!(got, want);
        assert!(!got.contains("mcp(*)"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn worker_rules_use_canonical_paths() {
        let base = agy_tmp("canon");
        let real = base.join("real");
        std::fs::create_dir_all(real.join("wt")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let wt = link.join("wt");
        let got = agy_worker_settings_json(&agy_policy(&wt), &base, None).unwrap();
        let canon = wt.canonicalize().unwrap();
        assert!(got.contains(&format!("write_file({})", canon.display())), "{got}");
        assert!(!got.contains("/link/"), "{got}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn worker_settings_refuse_a_missing_worktree() {
        let home = agy_tmp("mhome");
        let wt = home.join("nope");
        let e = agy_worker_settings_json(&agy_policy(&wt), &home, None).unwrap_err();
        assert!(e.starts_with("refusing to run agy: "), "{e}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn permissions_have_only_allow_and_deny_keys() {
        let home = agy_tmp("khome");
        let wt = agy_tmp("kwt");
        let servers = vec!["figma".to_string()];
        let all = [
            agy_reader_settings_json(&home),
            agy_web_settings_json(),
            agy_chat_settings_json(&home),
            agy_worker_settings_json(&agy_policy(&wt), &home, None).unwrap(),
            agy_worker_settings_json(&agy_policy(&wt), &home, Some(&servers)).unwrap(),
        ];
        for j in all {
            let v: Value = serde_json::from_str(&j).unwrap();
            let obj = v.as_object().unwrap();
            assert_eq!(obj.keys().collect::<Vec<_>>(), ["permissions"]);
            for k in obj["permissions"].as_object().unwrap().keys() {
                assert!(k == "allow" || k == "deny", "bad key {k}");
            }
        }
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn worker_settings_empty_mcp_allow_denies_all_mcp() {
        let home = agy_tmp("ehome");
        let wt = agy_tmp("ewt");
        let none = agy_worker_settings_json(&agy_policy(&wt), &home, None).unwrap();
        let empty: Vec<String> = vec![];
        let got = agy_worker_settings_json(&agy_policy(&wt), &home, Some(&empty)).unwrap();
        assert_eq!(got, none);
        assert!(got.contains(r#""mcp(*)""#));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn worker_settings_refuse_an_unsafe_server_name() {
        let home = agy_tmp("uhome");
        let wt = agy_tmp("uwt");
        for bad in ["*", "a/b", "a)", ""] {
            let names = vec!["ok".to_string(), bad.to_string()];
            let e = agy_worker_settings_json(&agy_policy(&wt), &home, Some(&names)).unwrap_err();
            assert_eq!(e, format!("refusing to run agy: MCP server name '{bad}' cannot be used in a rule"));
        }
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn worker_agent_is_shell_only() {
        // `allow write_file(<wt>)` let `write_file` create a NEW file anywhere through
        // `<wt>/../x`, and `edit_file` changed EXISTING files of the component root around a
        // worktree under `.mezkaa/wt/` (cli-facts "Path traversal", "Live run 2 findings"); the
        // shell held there. So the worker reads files and runs shell commands, nothing else
        // (ruling R27).
        let (_, text) = agy_agent_files().iter().find(|(f, _)| *f == "mezkaa-worker.md").unwrap();
        let tools = text.lines().find(|l| l.starts_with("tools:")).unwrap();
        assert_eq!(tools, "tools: [read_file, run_command]");
        assert!(!text.contains("write_file") && !text.contains("edit_file"), "{text}");
    }

    #[test]
    fn chat_agent_is_read_file_and_shell() {
        // Mohawer's `agy` turn reads files and runs shell commands; its settings allow no write,
        // so its shell changes nothing (fenced by the self-test's chat runs). No file tool
        // that writes.
        let (_, text) = agy_agent_files().iter().find(|(f, _)| *f == "mezkaa-chat.md").unwrap();
        let tools = text.lines().find(|l| l.starts_with("tools:")).unwrap();
        assert_eq!(tools, "tools: [read_file, run_command]");
        assert!(!text.contains("write_file") && !text.contains("edit_file"), "{text}");
        assert!(text.lines().any(|l| l == "excludeDefaultComponents: true"), "{text}");
        assert!(!agy_chat_settings_json(Path::new("/")).contains("\"allow\""), "no allow");
    }

    #[test]
    fn no_agy_settings_sets_agent_mode() {
        // `"agentMode": ""` made `agy` refuse every shell command (cli-facts "Live run 2
        // findings"): no settings builder may write that key, in any form.
        let home = std::env::temp_dir().join(format!("mezkaa-amode-home-{}", std::process::id()));
        let wt = std::env::temp_dir().join(format!("mezkaa-amode-wt-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let built = [
            agy_reader_settings_json(&home),
            agy_web_settings_json(),
            agy_chat_settings_json(&home),
            agy_worker_settings_json(&agy_policy(&wt), &home, None).unwrap(),
            agy_worker_settings_json(&agy_policy(&wt), &home, Some(&["figma".to_string()])).unwrap(),
        ];
        for s in &built {
            assert!(!s.to_lowercase().contains("agentmode"), "{s}");
        }
        // And no code outside the test modules names it.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = ["\nmod tests {", "\npub(crate) mod tests {"]
                    .iter()
                    .filter_map(|m| text.find(m))
                    .min()
                    .map_or(text.as_str(), |at| &text[..at]);
                assert!(!code.to_lowercase().contains("agentmode"), "{} names agentMode", path.display());
            }
        }
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn agent_files_have_the_exact_frontmatter() {
        let files = agy_agent_files();
        assert_eq!(files.len(), 4);
        let want: [(&str, &str, &str); 4] = [
            ("mezkaa-reader.md", AGY_READER, "[read_file]"),
            ("mezkaa-web.md", AGY_WEB, "[search_web]"),
            ("mezkaa-worker.md", AGY_WORKER, "[read_file, run_command]"),
            ("mezkaa-chat.md", AGY_CHAT, "[read_file, run_command]"),
        ];
        for ((file, name, tools), (f, text)) in want.iter().zip(files.iter()) {
            assert_eq!(file, f);
            let mut lines = text.lines();
            assert_eq!(lines.next(), Some("---"));
            let fm: Vec<&str> = lines.by_ref().take_while(|l| *l != "---").collect();
            let keys: Vec<&str> = fm.iter().map(|l| l.split(':').next().unwrap()).collect();
            assert_eq!(
                keys,
                ["name", "description", "mainAgent", "subagent", "excludeDefaultComponents", "tools"]
            );
            assert_eq!(fm[0], format!("name: {name}"));
            assert!(fm[1].starts_with("description: ") && fm[1].len() > 14);
            assert_eq!(fm[2], "mainAgent: true");
            assert_eq!(fm[3], "subagent: false");
            assert_eq!(fm[4], "excludeDefaultComponents: true");
            assert_eq!(fm[5], format!("tools: {tools}"));
            let body: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
            assert_eq!(body, ["You are run by Mezkaa. Follow the user prompt."]);
        }
    }
}
