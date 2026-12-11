//! Device (emulator/simulator) liveness gate for visual QC. QC needs a running
//! device; this module answers "does this component's platform need one, is one
//! live, and can we launch one" behind injectable traits so the decision logic is
//! testable without a real emulator. See docs/superpowers/specs/2026-07-25-*.

#![allow(dead_code)]

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceReq { Emulator, Simulator, Either, None }

/// Map a component's `[runner].type` to the device it needs for QC.
pub fn required_device(runner_type: &str) -> DeviceReq {
    match runner_type.trim() {
        "android" => DeviceReq::Emulator,
        "ios" => DeviceReq::Simulator,
        // "flutter" is the older spelling of "mobile" (any cross-platform app).
        "mobile" | "flutter" => DeviceReq::Either,
        _ => DeviceReq::None, // web / desktop / backend / none / unknown
    }
}

/// A reason autopilot cannot run for a component, with a human remedy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BlockingIssue {
    pub component: String,
    pub platform: String,
    pub reason: String,
    pub remedy: String,
}

/// Is a matching device booted right now? (Injected so tests need no emulator.)
pub trait DeviceProbe {
    fn emulator_live(&self) -> bool;
    fn simulator_live(&self) -> bool;
}

/// Boot a device. `Ok(())` once launched; `Err(reason)` on no-AVD/timeout/failure.
pub trait DeviceLauncher {
    fn launch_emulator(&self, device: Option<&str>) -> Result<(), String>;
    fn launch_simulator(&self, device: Option<&str>) -> Result<(), String>;
}

pub fn live_device(req: DeviceReq, probe: &dyn DeviceProbe) -> bool {
    match req {
        DeviceReq::Emulator => probe.emulator_live(),
        DeviceReq::Simulator => probe.simulator_live(),
        DeviceReq::Either => probe.emulator_live() || probe.simulator_live(),
        DeviceReq::None => true,
    }
}

fn platform_label(req: DeviceReq) -> &'static str {
    match req {
        DeviceReq::Emulator => "android",
        DeviceReq::Simulator => "ios",
        DeviceReq::Either => "mobile",
        DeviceReq::None => "none",
    }
}

fn issue(component: &str, req: DeviceReq, reason: &str, remedy: &str) -> BlockingIssue {
    BlockingIssue {
        component: component.to_string(),
        platform: platform_label(req).to_string(),
        reason: reason.to_string(),
        remedy: remedy.to_string(),
    }
}

/// Check → launch → verify. Ok(()) when a device is live (or none needed);
/// Err(BlockingIssue) when autopilot must be blocked for this component.
pub fn ensure_device(
    req: DeviceReq,
    device: Option<&str>,
    component: &str,
    probe: &dyn DeviceProbe,
    launcher: &dyn DeviceLauncher,
) -> Result<(), BlockingIssue> {
    if req == DeviceReq::None { return Ok(()); }
    if live_device(req, probe) { return Ok(()); }

    // iOS launch deferred (no iOS QC runner yet): report rather than half-boot.
    if req == DeviceReq::Simulator {
        return Err(issue(component, req,
            "iOS simulator QC not yet supported",
            "Use an Android component, or wait for iOS QC support"));
    }

    // Emulator or Either → try the Android emulator (only Android QC exists today).
    match launcher.launch_emulator(device) {
        Ok(()) if live_device(req, probe) => Ok(()),
        Ok(()) => Err(issue(component, req,
            "device launched but did not become ready",
            "Launch the emulator manually, then re-run Preflight")),
        Err(e) => Err(issue(component, req, &e,
            "Launch the emulator manually, then re-run Preflight")),
    }
}

/// True if `adb devices` output (past the header line) lists any device in
/// the `device` (ready) state — as opposed to absent, `offline`, or `unauthorized`.
pub fn parse_emulator_live(adb_devices_stdout: &str) -> bool {
    adb_devices_stdout.lines().skip(1).any(|l| l.trim().ends_with("\tdevice"))
}

/// argv for launching the Android emulator with a given AVD name.
pub fn emulator_launch_argv(avd: &str) -> Vec<String> {
    vec!["emulator".into(), "-avd".into(), avd.into()]
}

/// First AVD name from `emulator -list-avds` output, if any.
fn first_avd(list_stdout: &str) -> Option<String> {
    list_stdout.lines().map(|l| l.trim()).find(|l| !l.is_empty()).map(|s| s.to_string())
}

/// Production device I/O over the real adb/emulator CLIs.
pub struct RealDevice { pub boot_timeout_secs: u64 }
impl Default for RealDevice { fn default() -> Self { Self { boot_timeout_secs: 120 } } }

impl DeviceProbe for RealDevice {
    fn emulator_live(&self) -> bool {
        match crate::run_cmd_stdout_bytes(&["adb".into(), "devices".into()]) {
            Ok(out) => parse_emulator_live(&String::from_utf8_lossy(&out)),
            Err(_) => false, // fail-closed: can't tell → not live
        }
    }
    fn simulator_live(&self) -> bool {
        match crate::run_cmd_stdout_bytes(&["xcrun".into(),"simctl".into(),"list".into(),
            "devices".into(),"booted".into()]) {
            Ok(out) => String::from_utf8_lossy(&out).contains("(Booted)"),
            Err(_) => false,
        }
    }
}

impl DeviceLauncher for RealDevice {
    fn launch_emulator(&self, device: Option<&str>) -> Result<(), String> {
        // Resolve the AVD: explicit config, else the first `emulator -list-avds`.
        let avd = match device.map(str::trim).filter(|s| !s.is_empty()) {
            Some(d) => d.to_string(),
            None => {
                let list = crate::run_cmd_stdout_bytes(&["emulator".into(),"-list-avds".into()])
                    .map_err(|e| format!("could not list AVDs: {e}"))?;
                first_avd(&String::from_utf8_lossy(&list))
                    .ok_or_else(|| "no Android AVDs found".to_string())?
            }
        };
        // Spawn the emulator detached (it runs until quit); do not wait on it.
        crate::spawn_detached(&emulator_launch_argv(&avd))
            .map_err(|e| format!("failed to launch emulator '{avd}': {e}"))?;
        // Poll for boot-complete up to the timeout.
        let deadline = Instant::now() + Duration::from_secs(self.boot_timeout_secs);
        while Instant::now() < deadline {
            if let Ok(out) = crate::run_cmd_stdout_bytes(
                &["adb".into(),"shell".into(),"getprop".into(),"sys.boot_completed".into()]) {
                if String::from_utf8_lossy(&out).trim() == "1" { return Ok(()); }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        Err(format!("emulator '{avd}' did not finish booting within {}s", self.boot_timeout_secs))
    }
    fn launch_simulator(&self, _device: Option<&str>) -> Result<(), String> {
        Err("iOS simulator launch not yet implemented".into())
    }
}

#[cfg(test)]
mod real_device_tests {
    use super::*;
    #[test]
    fn parse_emulator_live_detects_ready_device() {
        let ready = "List of devices attached\nemulator-5554\tdevice\n";
        let none = "List of devices attached\n";
        let offline = "List of devices attached\nemulator-5554\toffline\n";
        assert!(parse_emulator_live(ready));
        assert!(!parse_emulator_live(none));
        assert!(!parse_emulator_live(offline));
    }
    #[test]
    fn emulator_launch_argv_uses_avd_name() {
        assert_eq!(emulator_launch_argv("Pixel_7_API_34"),
            vec!["emulator".to_string(), "-avd".into(), "Pixel_7_API_34".into()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn required_device_maps_runner_types() {
        assert_eq!(required_device("android"), DeviceReq::Emulator);
        assert_eq!(required_device("ios"), DeviceReq::Simulator);
        assert_eq!(required_device("mobile"), DeviceReq::Either);
        // The older spelling of "mobile" still maps the same way.
        assert_eq!(required_device("flutter"), DeviceReq::Either);
        assert_eq!(platform_label(DeviceReq::Either), "mobile");
        assert_eq!(required_device("web"), DeviceReq::None);
        assert_eq!(required_device("backend"), DeviceReq::None);
        assert_eq!(required_device(""), DeviceReq::None);
    }
}

#[cfg(test)]
mod ensure_tests {
    use super::*;
    struct Fake { emu: bool, sim: bool, launch: Result<(), String>, becomes_live: bool }
    impl DeviceProbe for std::cell::RefCell<Fake> {
        fn emulator_live(&self) -> bool { self.borrow().emu }
        fn simulator_live(&self) -> bool { self.borrow().sim }
    }
    impl DeviceLauncher for std::cell::RefCell<Fake> {
        fn launch_emulator(&self, _d: Option<&str>) -> Result<(), String> {
            let r = self.borrow().launch.clone();
            if r.is_ok() && self.borrow().becomes_live { self.borrow_mut().emu = true; }
            r
        }
        fn launch_simulator(&self, _d: Option<&str>) -> Result<(), String> {
            self.borrow().launch.clone()
        }
    }
    fn cell(f: Fake) -> std::cell::RefCell<Fake> { std::cell::RefCell::new(f) }

    #[test]
    fn none_req_always_ok() {
        let c = cell(Fake{emu:false,sim:false,launch:Err("x".into()),becomes_live:false});
        assert!(ensure_device(DeviceReq::None, None, "c", &c, &c).is_ok());
    }
    #[test]
    fn already_live_ok_without_launch() {
        let c = cell(Fake{emu:true,sim:false,launch:Err("should not launch".into()),becomes_live:false});
        assert!(ensure_device(DeviceReq::Emulator, None, "c", &c, &c).is_ok());
    }
    #[test]
    fn dead_then_launch_boots_ok() {
        let c = cell(Fake{emu:false,sim:false,launch:Ok(()),becomes_live:true});
        assert!(ensure_device(DeviceReq::Emulator, None, "c", &c, &c).is_ok());
    }
    #[test]
    fn dead_launch_fails_blocks() {
        let c = cell(Fake{emu:false,sim:false,launch:Err("no AVDs found".into()),becomes_live:false});
        let e = ensure_device(DeviceReq::Emulator, None, "lumen-cmp", &c, &c).unwrap_err();
        assert_eq!(e.component, "lumen-cmp");
        assert!(e.reason.contains("no AVDs"));
    }
    #[test]
    fn ios_reports_unsupported() {
        let c = cell(Fake{emu:false,sim:false,launch:Ok(()),becomes_live:true});
        let e = ensure_device(DeviceReq::Simulator, None, "c", &c, &c).unwrap_err();
        assert!(e.reason.contains("not yet supported"));
    }
}
