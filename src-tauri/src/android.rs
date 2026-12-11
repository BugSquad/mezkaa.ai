//! Runner + UiDriver for Android: thin, injectable wrappers over `gradlew` and
//! `adb`. The exec side is passed in as a closure so the logic is unit-testable
//! and the pipeline can run against a fake device in tests.

use std::path::Path;

pub fn gradle_install_argv() -> Vec<String> {
    vec!["./gradlew".into(), ":composeApp:installDebug".into()]
}

/// Deep-link when a route is given (`am start -a VIEW -d <route>`), else launch
/// the package's default launcher activity via monkey.
pub fn am_start_argv(package: &str, route: Option<&str>) -> Vec<String> {
    match route {
        Some(r) => vec![
            "adb".into(), "shell".into(), "am".into(), "start".into(),
            "-a".into(), "android.intent.action.VIEW".into(),
            "-d".into(), r.into(), package.into(),
        ],
        None => vec![
            "adb".into(), "shell".into(), "monkey".into(),
            "-p".into(), package.into(), "-c".into(),
            "android.intent.category.LAUNCHER".into(), "1".into(),
        ],
    }
}

/// Build + install the debug APK. No launch — the caller (or a Maestro flow's
/// `launchApp`) does that. `run(bin, args, cwd)` executes one command; injected.
pub fn gradle_install(
    component_root: &Path,
    run: &mut dyn FnMut(&str, &[String], &Path) -> Result<(), String>,
) -> Result<(), String> {
    let g = gradle_install_argv();
    run(&g[0], &g[1..], component_root)
}

pub fn screencap_argv() -> Vec<String> {
    vec!["adb".into(), "exec-out".into(), "screencap".into(), "-p".into()]
}

/// Build+install the debug APK, then launch the target screen. `run(bin, args, cwd)`
/// executes one command; injected so tests need no device.
pub fn install_and_launch(
    component_root: &Path,
    package: &str,
    route: Option<&str>,
    run: &mut dyn FnMut(&str, &[String], &Path) -> Result<(), String>,
) -> Result<(), String> {
    gradle_install(component_root, run)?;
    let a = am_start_argv(package, route);
    run(&a[0], &a[1..], component_root)?;
    Ok(())
}

/// Capture a screenshot via `adb exec-out screencap -p` (raw PNG bytes on stdout)
/// and write it to `out_path`. `run_capture(args)` returns stdout bytes; injected.
pub fn capture_screenshot(
    out_path: &Path,
    run_capture: &mut dyn FnMut(&[String]) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let args = screencap_argv(); // exec-out streams the PNG to stdout
    let png = run_capture(&args)?;
    if png.is_empty() {
        return Err("screencap returned no bytes (no device / wrong screen?)".into());
    }
    std::fs::write(out_path, png).map_err(|e| format!("write screenshot: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn install_argv_is_stable() {
        assert_eq!(gradle_install_argv(), vec!["./gradlew".to_string(), ":composeApp:installDebug".into()]);
    }

    #[test]
    fn gradle_install_runs_only_gradle_no_am() {
        let mut calls: Vec<String> = Vec::new();
        let mut run = |bin: &str, args: &[String], _cwd: &Path| -> Result<(), String> {
            calls.push(format!("{bin} {}", args.join(" ")));
            Ok(())
        };
        gradle_install(Path::new("/repo"), &mut run).unwrap();
        assert_eq!(calls.len(), 1, "gradle_install must issue exactly one command");
        assert!(calls[0].contains("gradlew"));
        assert!(!calls[0].contains("am"), "gradle_install must not launch");
    }

    #[test]
    fn am_start_with_route_is_a_deep_link() {
        let a = am_start_argv("com.lumen.app", Some("app://destinations"));
        assert_eq!(a[0], "adb");
        assert!(a.contains(&"am".to_string()));
        assert!(a.contains(&"android.intent.action.VIEW".to_string()));
        assert!(a.contains(&"app://destinations".to_string()));
    }

    #[test]
    fn am_start_without_route_launches_main() {
        let a = am_start_argv("com.lumen.app", None);
        assert!(a.iter().any(|s| s.contains("com.lumen.app")));
        assert!(!a.contains(&"android.intent.action.VIEW".to_string()));
    }

    #[test]
    fn install_and_launch_runs_gradle_then_am() {
        let mut calls: Vec<String> = Vec::new();
        let mut run = |bin: &str, args: &[String], _cwd: &Path| -> Result<(), String> {
            calls.push(format!("{bin} {}", args.join(" ")));
            Ok(())
        };
        install_and_launch(Path::new("/repo"), "com.lumen.app", Some("app://x"), &mut run).unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains("gradlew"));
        assert!(calls[1].contains("adb") && calls[1].contains("app://x"));
    }

    #[test]
    fn screencap_argv_streams_to_stdout() {
        // No trailing device-path arg: `screencap -p` with no argument writes
        // the PNG to stdout under `adb exec-out`. A trailing "-" would instead
        // be treated as a literal on-device output filename, leaving stdout
        // empty.
        assert_eq!(
            screencap_argv(),
            vec!["adb".to_string(), "exec-out".into(), "screencap".into(), "-p".into()]
        );
    }

    #[test]
    fn capture_writes_png_bytes() {
        let dir = std::env::temp_dir().join(format!("qc_cap_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("shot.png");
        let mut run_capture = |_args: &[String]| -> Result<Vec<u8>, String> { Ok(vec![0x89, b'P', b'N', b'G']) };
        capture_screenshot(&out, &mut run_capture).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), vec![0x89, b'P', b'N', b'G']);

        let mut empty = |_a: &[String]| -> Result<Vec<u8>, String> { Ok(vec![]) };
        assert!(capture_screenshot(&out, &mut empty).is_err());
    }
}
