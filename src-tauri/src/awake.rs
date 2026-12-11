//! Keeps the Mac awake while a run is active: one `caffeinate -i -w <pid>`
//! child, held from the moment a run leaves `stopped` until it returns to it.
//!
//! Limits and rules:
//! - macOS only; on any other system `set` does nothing.
//! - A `caffeinate` that fails to start is logged and the run goes on. Nothing
//!   here may fail, delay or panic a run.
//! - `-i` stops idle sleep only, and `-w` ends the child when Mezkaa's own
//!   process ends, so a crash cannot leave the Mac awake for good.
//! - Lock order is `Awake`, then `OrchState`: `release_unless` peeks at the
//!   run's mode while holding `Awake`'s lock. So nothing may take `Awake`
//!   while holding `OrchState` (or `Db`); callers drop theirs before `set` or
//!   `release_unless`.
//! - A run's end releases through `release_unless`, not a blind kill, so a late
//!   release cannot take the child of a run that started meanwhile.
//! - The setting is read at the start of a run only, never mid-run.

use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

/// The held `caffeinate` child, if any. Managed state.
#[derive(Default)]
pub struct Awake(pub(crate) Mutex<Option<Child>>);

/// The command line of the child, for watching process `pid`.
pub fn argv(pid: u32) -> Vec<String> {
    ["/usr/bin/caffeinate", "-i", "-w", &pid.to_string()].iter().map(|s| s.to_string()).collect()
}

impl Awake {
    /// `true`: hold a running child (nothing when one is already running).
    /// `false`: kill and reap the held child. Safe to repeat.
    pub fn set(&self, want: bool) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut held = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if want {
            if let Some(child) = held.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    return;
                }
            }
            let args = argv(std::process::id());
            match Command::new(&args[0])
                .args(&args[1..])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => *held = Some(child),
                Err(e) => {
                    *held = None;
                    eprintln!("mezkaa: could not start caffeinate: {e}");
                }
            }
        } else if let Some(mut child) = held.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Kills and reaps the held child unless `still_active()` says a run is
    /// active now. Runs under this module's lock, so it cannot interleave with
    /// `set(true)`. With no child held it does nothing and does not call the
    /// check.
    pub fn release_unless(&self, still_active: impl FnOnce() -> bool) {
        let mut held = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if held.is_some() && !still_active() {
            if let Some(mut child) = held.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Whether a child is held (it may have died since). Read by tests only.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn held(&self) -> bool {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ends a test with `set(false)`, a failed assertion included.
    struct Release<'a>(&'a Awake);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    #[test]
    fn argv_shape() {
        assert_eq!(argv(42), vec!["/usr/bin/caffeinate", "-i", "-w", "42"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn set_is_safe_to_repeat() {
        let a = Awake::default();
        let _release = Release(&a);
        let id = |a: &Awake| a.0.lock().unwrap().as_ref().map(|c| c.id());
        a.set(true);
        a.set(true);
        assert!(a.held());
        let first = id(&a);
        a.set(true);
        assert_eq!(id(&a), first, "the same child after a repeat");
        a.set(false);
        a.set(false);
        assert!(!a.held());
        a.set(true);
        assert!(a.held());
        assert_ne!(id(&a), first, "a new child");
        a.set(false);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_that_died_is_replaced() {
        let a = Awake::default();
        let _release = Release(&a);
        a.set(true);
        {
            let mut g = a.0.lock().unwrap();
            let c = g.as_mut().unwrap();
            c.kill().unwrap();
            c.wait().unwrap();
        }
        a.set(true);
        assert!(a.held());
        assert!(matches!(a.0.lock().unwrap().as_mut().unwrap().try_wait(), Ok(None)), "the new child runs");
        a.set(false);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn release_unless_keeps_the_child_while_a_run_is_active() {
        let a = Awake::default();
        let _release = Release(&a);
        a.set(true);
        let first = a.0.lock().unwrap().as_ref().map(|c| c.id());
        a.release_unless(|| true);
        assert!(a.held());
        assert_eq!(a.0.lock().unwrap().as_ref().map(|c| c.id()), first);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn release_unless_lets_go_when_no_run_is_active() {
        let a = Awake::default();
        let _release = Release(&a);
        a.set(true);
        a.release_unless(|| false);
        assert!(!a.held());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_late_release_does_not_take_the_next_runs_child() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let a = Awake::default();
        let _release = Release(&a);
        let active = AtomicBool::new(true);
        a.set(true); // run A
        active.store(false, Ordering::SeqCst); // A ended
        active.store(true, Ordering::SeqCst); // run B started
        a.set(true);
        a.release_unless(|| active.load(Ordering::SeqCst)); // A's late release
        assert!(a.held());
    }

    #[test]
    fn release_unless_with_nothing_held_is_harmless_and_skips_the_check() {
        let a = Awake::default();
        a.release_unless(|| panic!("the check must not run with nothing held"));
        assert!(!a.held());
    }
}
