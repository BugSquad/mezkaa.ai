//! The update check, the background download, and install through the gate; no
//! UI and no OS notification.
//!
//! [`spawn_checker`] checks the feed 10 s after launch, then every 24 h, on a
//! thread of its own; the check and the download run on `tauri::async_runtime`.
//! A newer update is downloaded (and its signature verified by the plugin)
//! without installing it, kept in memory in [`Updater`] and announced with the
//! `update-ready` event. Nothing is stored: a new process checks again.
//!
//! [`update_install`] closes the update gate (`update_gate::GATE`, idle twice,
//! [`update_gate::SETTLE`] apart) before it installs, off the main thread. On
//! success the gate stays closed and the app restarts through
//! `request_restart`, so `run()`'s `RunEvent::ExitRequested` cleanup runs; on
//! failure the update is put back and the gate reopens.
//!
//! The updater never checks in a `uitest`/`webdriver` build; a debug build
//! checks only when `MEZKAA_UPDATE_FEED` is set, and a release build ignores
//! that override ([`feed_choice`]). A copy not running from an `.app` bundle
//! neither checks nor installs ([`installed_app`]): the plugin replaces the
//! executable's folder, which there is a build folder. A non-https feed is allowed by the plugin
//! only in a debug build. Every failure is one `[mezkaa] update: …` line with
//! no URL and no key ([`log_text`]).

use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::update_gate;

/// The event that tells the window an update is ready.
pub const EVENT: &str = "update-ready";
/// A debug build's test feed, and its public key (optional).
const FEED_ENV: &str = "MEZKAA_UPDATE_FEED";
const PUBKEY_ENV: &str = "MEZKAA_UPDATE_PUBKEY";
const FIRST_CHECK: Duration = Duration::from_secs(10);
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// The notes shown under "Mezkaa {version} is ready": at most this many characters.
const NOTES_CAP: usize = 300;
const NOTES_LINES: usize = 3;
const NONE_READY: &str = "Couldn't install the update: no update is ready";
/// The refusal for a copy the plugin would not install into: its install path is
/// the executable's folder, which outside an `.app` is a build folder.
pub const NOT_INSTALLED: &str = "Couldn't install the update: this copy isn't an installed app.";

/// What the window shows for a ready update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReady {
    pub version: String,
    pub notes: String,
}

/// Where the check looks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    /// `tauri.conf.json`'s `plugins.updater` endpoint and key.
    Default,
    /// A debug build's test feed (`MEZKAA_UPDATE_FEED`), with its key when given.
    Custom { url: String, pubkey: Option<String> },
}

/// Which feed to check, or `None` for no check at all.
pub fn feed_choice(debug: bool, test_build: bool, env_feed: Option<String>, env_pubkey: Option<String>) -> Option<Feed> {
    if test_build {
        return None;
    }
    if !debug {
        return Some(Feed::Default);
    }
    let url = env_feed.map(|u| u.trim().to_string()).filter(|u| !u.is_empty())?;
    let pubkey = env_pubkey.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    Some(Feed::Custom { url, pubkey })
}

/// The first three non-empty lines of the release notes, Markdown markers
/// (`#`, `-`, `*`) stripped, capped at 300 characters.
pub fn notes_head(body: &str) -> String {
    let lines: Vec<&str> = body
        .lines()
        .map(|l| l.trim_start_matches(|c: char| c == '#' || c == '-' || c == '*' || c.is_whitespace()).trim_end())
        .filter(|l| !l.is_empty())
        .take(NOTES_LINES)
        .collect();
    lines.join("\n").chars().take(NOTES_CAP).collect::<String>().trim_end().to_string()
}

/// Whether `found` should replace the update already ready (none ready: yes).
pub fn newer(current_ready: Option<&str>, found: &str) -> bool {
    let Ok(found) = semver::Version::parse(found) else { return false };
    match current_ready {
        None => true,
        Some(ready) => semver::Version::parse(ready).map_or(true, |ready| found > ready),
    }
}

/// What the checker does after a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Keep what is ready (or nothing); emit nothing.
    Keep,
    /// Download the found update; it replaces the ready one once verified.
    Download,
}

/// The checker's decision: `check` is the found version, `Ok(None)` for none,
/// or the error. A failed check keeps the ready update.
pub fn next_step(ready: Option<&str>, check: Result<Option<&str>, &str>) -> Step {
    match check {
        Ok(Some(found)) if newer(ready, found) => Step::Download,
        _ => Step::Keep,
    }
}

/// Whether `exe` runs from inside an app bundle (`<name>.app/Contents/MacOS/<exe>`),
/// the only layout the plugin replaces as a whole.
pub fn installed_app(exe: &std::path::Path) -> bool {
    let name = |p: Option<&std::path::Path>| p.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    let macos = exe.parent();
    let contents = macos.and_then(|p| p.parent());
    let bundle = contents.and_then(|p| p.parent());
    let is_app = name(bundle).is_some_and(|n| n.len() > ".app".len() && n.ends_with(".app"));
    exe.file_name().is_some() && name(macos).as_deref() == Some("MacOS") && name(contents).as_deref() == Some("Contents") && is_app
}

/// [`installed_app`] for this process.
fn running_installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| installed_app(&exe))
}

/// Puts a taken update back after a failed install, unless the checker stored
/// one meanwhile (found while the slot was empty, so at least as new as the
/// running app); that one stays.
fn put_back<T>(slot: &mut Option<T>, item: T) {
    if slot.is_none() {
        *slot = Some(item);
    }
}

/// An error's text for the log: every `http://` or `https://` address becomes `<url>`.
pub fn log_text(err: &str) -> String {
    let mut out = String::with_capacity(err.len());
    let mut rest = err;
    while let Some(at) = url_start(rest) {
        out.push_str(&rest[..at]);
        out.push_str("<url>");
        let tail = &rest[at..];
        let end = tail.find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']')).unwrap_or(tail.len());
        // A sentence's full stop after the address stays.
        let end = if tail[..end].ends_with(['.', ',', ';', ':']) { end - 1 } else { end };
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Where the first `http://` or `https://` (any case) starts in `text`.
fn url_start(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    [lower.find("http://"), lower.find("https://")].into_iter().flatten().min()
}

fn log(stage: &str, err: &str) {
    eprintln!("[mezkaa] update: {stage}: {}", log_text(err));
}

/// A downloaded, verified update waiting for "Restart to update".
pub struct Ready {
    update: tauri_plugin_updater::Update,
    bytes: Vec<u8>,
    info: UpdateReady,
}

/// The ready update, in memory only. Its lock is a leaf: never held across a
/// network call, an emit, the gate's close or the install.
#[derive(Default)]
pub struct Updater(Mutex<Option<Ready>>);

impl Updater {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Ready>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn status(&self) -> Option<UpdateReady> {
        self.slot().as_ref().map(|r| r.info.clone())
    }

    fn ready_version(&self) -> Option<String> {
        self.slot().as_ref().map(|r| r.info.version.clone())
    }

    /// Stores `ready` when it is newer than the one held; returns what to announce.
    fn store(&self, ready: Ready) -> Option<UpdateReady> {
        let mut slot = self.slot();
        if !newer(slot.as_ref().map(|r| r.info.version.as_str()), &ready.info.version) {
            return None;
        }
        let info = ready.info.clone();
        *slot = Some(ready);
        Some(info)
    }

    fn take(&self) -> Option<Ready> {
        self.slot().take()
    }

    fn put_back(&self, ready: Ready) {
        put_back(&mut self.slot(), ready);
    }
}

/// Starts the background check, unless [`feed_choice`] says there is none.
pub fn spawn_checker(app: &AppHandle) {
    let feed = feed_choice(
        cfg!(debug_assertions),
        crate::uitest::has_driver(),
        std::env::var(FEED_ENV).ok(),
        std::env::var(PUBKEY_ENV).ok(),
    );
    let Some(feed) = feed else { return };
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("mezkaa-updater".into()).spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        loop {
            survive_panic(|| tauri::async_runtime::block_on(check_once(&app, &feed)));
            std::thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        log("could not start the check", &e.to_string());
    }
}

/// Runs one check; a panic inside it is caught and logged, so it ends that check
/// only and the checker's loop goes on. False when it panicked.
fn survive_panic(f: impl FnOnce()) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(_) => {
            eprintln!("[mezkaa] update: check panicked");
            false
        }
    }
}

/// One check: find, decide, download, store, announce. No lock is held across
/// the network or the emit.
async fn check_once(app: &AppHandle, feed: &Feed) {
    // The plugin would replace the executable's folder: outside an `.app` that is a
    // build folder, so such a copy downloads nothing and is offered no restart.
    if !running_installed() {
        return log("not checking", "this copy isn't an installed app");
    }
    let mut builder = app.updater_builder();
    if let Feed::Custom { url, pubkey } = feed {
        let url = match tauri::Url::parse(url) {
            Ok(u) => u,
            Err(e) => return log("the test feed is not a URL", &e.to_string()),
        };
        builder = match builder.endpoints(vec![url]) {
            Ok(b) => b,
            Err(e) => return log("the test feed was refused", &e.to_string()),
        };
        if let Some(key) = pubkey {
            builder = builder.pubkey(key.clone());
        }
    }
    let checker = match builder.build() {
        Ok(c) => c,
        Err(e) => return log("could not set up the check", &e.to_string()),
    };
    let ready = app.state::<Updater>().ready_version();
    let found = checker.check().await;
    let step = match &found {
        Ok(f) => next_step(ready.as_deref(), Ok(f.as_ref().map(|u| u.version.as_str()))),
        Err(e) => {
            log("check failed", &e.to_string());
            next_step(ready.as_deref(), Err("check failed"))
        }
    };
    let (Step::Download, Ok(Some(update))) = (step, found) else { return };
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(b) => b,
        Err(e) => return log("download failed", &e.to_string()),
    };
    let info = UpdateReady { version: update.version.clone(), notes: notes_head(update.body.as_deref().unwrap_or("")) };
    let Some(info) = app.state::<Updater>().store(Ready { update, bytes, info }) else { return };
    if let Err(e) = app.emit(EVENT, &info) {
        log("could not tell the window", &e.to_string());
    }
}

/// The update ready to install, if any.
#[tauri::command]
pub fn update_status(updater: tauri::State<'_, Updater>) -> Option<UpdateReady> {
    updater.status()
}

/// "Restart to update": closes the gate, installs, restarts. Runs off the main
/// thread: the gate's settle waits, and on macOS the install may ask the main
/// thread for an admin prompt and wait for its answer.
#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !running_installed() {
            return Err(NOT_INSTALLED.to_string());
        }
        let updater = app.state::<Updater>();
        if updater.status().is_none() {
            return Err(NONE_READY.to_string());
        }
        let closed = update_gate::GATE.close(|| crate::activity_now(&app), update_gate::SETTLE)?;
        let Some(ready) = updater.take() else { return Err(NONE_READY.to_string()) };
        match ready.update.install(&ready.bytes) {
            Ok(()) => {
                closed.keep();
                app.request_restart();
                Ok(())
            }
            Err(e) => {
                updater.put_back(ready);
                drop(closed);
                log("install failed", &e.to_string());
                Err(format!("Couldn't install the update: {e}"))
            }
        }
    })
    .await
    .map_err(|e| format!("Couldn't install the update: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn feed_choice_table() {
        let custom = Feed::Custom { url: "http://127.0.0.1:8765/latest.json".into(), pubkey: s("KEY") };
        // A release build checks the default feed.
        assert_eq!(feed_choice(false, false, None, None), Some(Feed::Default));
        // A debug build checks nothing without a test feed.
        assert_eq!(feed_choice(true, false, None, None), None);
        assert_eq!(feed_choice(true, false, s(""), None), None);
        // A debug build with a test feed checks it, with or without a key.
        assert_eq!(feed_choice(true, false, s("http://127.0.0.1:8765/latest.json"), s("KEY")), Some(custom));
        assert_eq!(
            feed_choice(true, false, s("http://x/latest.json"), None),
            Some(Feed::Custom { url: "http://x/latest.json".into(), pubkey: None })
        );
        // A test build (uitest or webdriver) never checks, whatever the env.
        for debug in [true, false] {
            assert_eq!(feed_choice(debug, true, None, None), None);
            assert_eq!(feed_choice(debug, true, s("http://x/latest.json"), s("KEY")), None);
        }
        // A release build ignores the override.
        assert_eq!(feed_choice(false, false, s("http://x/latest.json"), s("KEY")), Some(Feed::Default));
    }

    #[test]
    fn notes_head_takes_three_lines_plain() {
        assert_eq!(notes_head("# Title\n\n- a\n- b\n- c\n- d"), "Title\na\nb");
        assert_eq!(notes_head("* one\r\n## two\n  - three\nfour"), "one\ntwo\nthree");
        assert_eq!(notes_head(""), "");
        assert_eq!(notes_head("\n\n#\n-\n"), "");
        let long = "x".repeat(500);
        assert_eq!(notes_head(&long).chars().count(), 300);
        let wide = "é".repeat(400);
        assert_eq!(notes_head(&wide).chars().count(), 300, "the cap counts characters, not bytes");
    }

    #[test]
    fn newer_update_replaces_ready_one() {
        assert!(newer(None, "0.2.0"));
        assert!(newer(Some("0.2.0"), "0.3.0"));
        assert!(!newer(Some("0.3.0"), "0.2.0"));
        assert!(!newer(Some("0.2.0"), "0.2.0"));
        assert!(newer(Some("0.9.0"), "0.10.0"), "compared as versions, not text");
    }

    #[test]
    fn a_failed_check_keeps_the_ready_update() {
        assert_eq!(next_step(Some("0.2.0"), Err("offline")), Step::Keep);
        assert_eq!(next_step(None, Err("offline")), Step::Keep);
        assert_eq!(next_step(Some("0.2.0"), Ok(None)), Step::Keep);
        assert_eq!(next_step(Some("0.2.0"), Ok(Some("0.2.0"))), Step::Keep);
        assert_eq!(next_step(Some("0.3.0"), Ok(Some("0.2.0"))), Step::Keep);
        assert_eq!(next_step(Some("0.2.0"), Ok(Some("0.3.0"))), Step::Download);
        assert_eq!(next_step(None, Ok(Some("0.2.0"))), Step::Download);
    }

    #[test]
    fn only_an_app_bundle_is_an_installed_app() {
        use std::path::Path;
        assert!(installed_app(Path::new("/Applications/Mezkaa.app/Contents/MacOS/mezkaa-app")));
        assert!(installed_app(Path::new(
            "/Users/x/mezkaa/src-tauri/target/debug/bundle/macos/Mezkaa.app/Contents/MacOS/mezkaa-app"
        )));
        assert!(!installed_app(Path::new("/Users/x/mezkaa/src-tauri/target/debug/mezkaa-app")));
        assert!(!installed_app(Path::new("/Users/x/Contents/MacOS/mezkaa-app")), "no .app above");
        assert!(!installed_app(Path::new("/Applications/Mezkaa.app/Contents/mezkaa-app")));
        assert!(!installed_app(Path::new("mezkaa-app")));
        assert!(!installed_app(Path::new("/")));
    }

    /// An unbundled copy neither downloads (no "Restart to update" offered) nor
    /// installs (refused before the gate closes).
    #[test]
    fn an_unbundled_copy_neither_downloads_nor_installs() {
        let once = body_of(code(), "async fn check_once(");
        let at = |w: &str| once.find(w).unwrap_or_else(|| panic!("{w} in {once}"));
        assert!(at("if !running_installed() {") < at("builder.build()"));
        let install = body_of(code(), "pub async fn update_install(");
        let at = |w: &str| install.find(w).unwrap_or_else(|| panic!("{w} in {install}"));
        assert!(at("if !running_installed() {\n            return Err(NOT_INSTALLED.to_string());") < at("GATE.close("));
        assert_eq!(NOT_INSTALLED, "Couldn't install the update: this copy isn't an installed app.");
    }

    /// A failed install puts its update back, unless the checker stored a newer one meanwhile.
    #[test]
    fn a_failed_install_never_replaces_a_newer_ready_update() {
        let mut empty: Option<&str> = None;
        put_back(&mut empty, "0.2.0");
        assert_eq!(empty, Some("0.2.0"));
        let mut newer_one = Some("0.3.0");
        put_back(&mut newer_one, "0.2.0");
        assert_eq!(newer_one, Some("0.3.0"));
    }

    #[test]
    fn log_text_drops_urls() {
        let e = "error sending request for url (https://github.com/BugSquad/x/latest.json?k=v): timed out";
        assert_eq!(log_text(e), "error sending request for url (<url>): timed out");
        assert_eq!(log_text("bad http://127.0.0.1:8765/a and HTTPS://h/b."), "bad <url> and <url>.");
        assert_eq!(log_text("no address here"), "no address here");
    }

    fn body_of<'a>(src: &'a str, sig: &str) -> &'a str {
        let f = &src[src.find(sig).unwrap_or_else(|| panic!("{sig}"))..];
        &f[..f.find("\n}\n").unwrap()]
    }

    fn code() -> &'static str {
        let src = include_str!("updater.rs");
        &src[..src.find("#[cfg(test)]\nmod tests").unwrap()]
    }

    /// The gate closes before the install; it stays closed only once the install
    /// succeeded, right before the restart; a failure puts the update back and
    /// reopens the gate.
    #[test]
    fn install_closes_the_gate_first() {
        let body = body_of(code(), "pub async fn update_install(");
        let at = |w: &str| body.find(w).unwrap_or_else(|| panic!("{w} in {body}"));
        assert!(at("update_gate::GATE.close(|| crate::activity_now(&app), update_gate::SETTLE)?;") < at(".install("));
        assert!(at(".install(") < at("closed.keep();"));
        assert!(at("closed.keep();") < at("app.request_restart();"));
        assert_eq!(body.matches("closed.keep();").count(), 1);
        let failed = &body[at("Err(e) => {")..];
        assert!(failed.find("updater.put_back(ready);").unwrap() < failed.find("drop(closed);").unwrap());
        // Task 2's carry-over: no busy entry around the close (it would count as work).
        assert!(!body.contains("busy("), "{body}");
        // The ExitRequested cleanup must run: nothing prevents the exit.
        assert!(!include_str!("lib.rs").contains("prevent_exit"));
    }

    /// The install runs off the main thread: an async command handing the work
    /// to `spawn_blocking`.
    #[test]
    fn install_runs_off_the_main_thread() {
        let body = body_of(code(), "pub async fn update_install(");
        let at = |w: &str| body.find(w).unwrap_or_else(|| panic!("{w} in {body}"));
        assert!(at("tauri::async_runtime::spawn_blocking(move || {") < at("GATE.close("));
    }

    /// The checker never starts without a feed; the network and the emit run
    /// with no lock of `Updater` held (its methods take and drop it).
    #[test]
    fn the_checker_holds_no_lock_across_the_network() {
        let spawn = body_of(code(), "pub fn spawn_checker(");
        assert!(spawn.find("let Some(feed) = feed else { return };").unwrap() < spawn.find(".spawn(").unwrap());
        let once = body_of(code(), "async fn check_once(");
        assert!(!once.contains(".lock()") && !once.contains(".slot()"), "{once}");
        assert!(once.find("checker.check().await").unwrap() < once.find("app.emit(EVENT").unwrap());
    }

    /// The plugin is registered, its state managed, the checker started and the two
    /// commands registered; the window gets no permission for the plugin's own commands.
    #[test]
    fn the_updater_is_wired() {
        let lib = include_str!("lib.rs");
        let run = &lib[lib.find("pub fn run() {").unwrap()..];
        let setup = &run[run.find(".setup(|app| {").unwrap()..run.find(".invoke_handler(").unwrap()];
        assert!(run.find(".plugin(tauri_plugin_updater::Builder::new().build())").unwrap() < run.find(".setup(|app| {").unwrap());
        assert!(setup.find("app.manage(updater::Updater::default());").unwrap() < setup.find("updater::spawn_checker(app.handle());").unwrap());
        let h = &lib[lib.find("tauri::generate_handler![").unwrap()..];
        let h = &h[..h.find(']').unwrap()];
        for c in ["updater::update_status", "updater::update_install"] {
            assert!(h.lines().any(|l| l.trim().trim_end_matches(',') == c), "{c} is not in generate_handler!");
        }
        assert!(!include_str!("../capabilities/default.json").contains("updater"));
    }

    /// `tauri.conf.json` points at the release feed with a key, and never allows an
    /// insecure feed (the plugin allows http in a debug build only).
    #[test]
    fn the_config_names_the_release_feed() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let u = &conf["plugins"]["updater"];
        assert_eq!(
            u["endpoints"],
            serde_json::json!(["https://github.com/BugSquad/mezkaa.ai/releases/latest/download/latest.json"])
        );
        assert!(u["pubkey"].as_str().is_some_and(|k| k.len() > 40 && !k.contains(char::is_whitespace)));
        assert!(u.get("dangerousInsecureTransportProtocol").is_none());
    }

    /// The release overlay adds the updater artifacts and nothing else: no `build` key, so
    /// no `features` (a release build uses default features only, never `webdriver`/`uitest`).
    #[test]
    fn the_release_overlay_sets_no_build_features() {
        let overlay: serde_json::Value = serde_json::from_str(include_str!("../tauri.release.conf.json")).unwrap();
        assert!(overlay.get("build").is_none(), "{overlay}");
        assert_eq!(overlay["bundle"]["createUpdaterArtifacts"], serde_json::json!(true));
    }

    /// A panic inside one check is caught and logged; the next check still runs.
    #[test]
    fn a_panicking_check_does_not_end_the_checker() {
        let mut runs = 0;
        let mut kept = Vec::new();
        for i in 0..3 {
            kept.push(survive_panic(|| {
                runs += 1;
                if i == 0 {
                    panic!("one bad check");
                }
            }));
        }
        assert_eq!(runs, 3);
        assert_eq!(kept, [false, true, true]);
    }

    /// The loop wraps every check in `survive_panic` (`catch_unwind`), which logs the line.
    #[test]
    fn the_check_loop_survives_a_panic() {
        let spawn = body_of(code(), "pub fn spawn_checker(");
        let looped = &spawn[spawn.find("loop {").expect("the loop stays")..];
        assert!(looped.contains("survive_panic(|| tauri::async_runtime::block_on(check_once(&app, &feed)));"), "{looped}");
        assert_eq!(spawn.matches("check_once(").count(), 1, "{spawn}");
        let guard = body_of(code(), "fn survive_panic(");
        assert!(guard.contains("std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))"), "{guard}");
        assert!(guard.contains("eprintln!(\"[mezkaa] update: check panicked\");"), "{guard}");
    }
}
