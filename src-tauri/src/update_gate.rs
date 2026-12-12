//! The update gate: the one flag that closes every start path while an update
//! installs and the app relaunches. While it is closed no build run, roadmap
//! run, chat turn, tool install or engine child starts: `uitest::refuse_run`,
//! `uitest::refuse_install`, the first statement of `engine::spawn_stream_core`
//! (the one place an engine child starts) and `chat_turn::send_from` ask
//! [`refuse`] first, and so do the Trello import (`trello::trello_import`, which
//! skips `refuse_run` without enhance) and the Settings sign-in test
//! (`probe_engine_auth` in `lib.rs`).
//!
//! [`Gate::close`] closes it only when the app is idle: it reads the activity
//! (`activity_now` in `lib.rs`), closes the gate, waits [`SETTLE`] so a start
//! that passed its check just before the close has registered, and reads the
//! activity again. Any work at either read refuses with the reason and leaves
//! the gate open. The [`Closed`] it returns reopens the gate when dropped (a
//! failed install), unless [`Closed::keep`] was called because the app is
//! restarting. Nothing is stored: a new process starts with the gate open.
//!
//! Tests use local [`Gate`] values and never close [`GATE`], which every test
//! that starts an engine stand-in passes through.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const UPDATING_REFUSED: &str = "Mezkaa is restarting to update.";

/// How long `close` waits between closing the gate and its second read.
pub const SETTLE: Duration = Duration::from_secs(2);

/// Why the install waits, shown under "Restart to update".
const WAITS: &str = "Waits for the current work to finish";

/// What runs now, read each part under its own lock alone (`activity_now` in `lib.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activity {
    /// Entries on the working line (`busy::Busy`).
    pub busy_jobs: usize,
    /// A build run's mode is not `stopped`.
    pub session_active: bool,
    /// Agent runs in `runtime::RunRegistry`.
    pub build_runs: usize,
    /// A roadmap generation or ticket writing holds `roadmap_run::Registry`.
    pub roadmap_job: bool,
    /// Chat turns in `chat_turn::ChatRuns`.
    pub chat_turns: usize,
}

/// `None` when nothing runs; else the line the install shows while it waits.
pub fn waiting_reason(a: &Activity) -> Option<String> {
    let idle = a.busy_jobs == 0 && !a.session_active && a.build_runs == 0 && !a.roadmap_job && a.chat_turns == 0;
    if idle {
        None
    } else {
        Some(WAITS.to_string())
    }
}

/// The flag: `true` while an update installs.
pub struct Gate(AtomicBool);

impl Gate {
    pub const fn new() -> Gate {
        Gate(AtomicBool::new(false))
    }

    /// Ok while open; `Err(UPDATING_REFUSED)` while closed.
    pub fn refuse(&self) -> Result<(), String> {
        if self.0.load(Ordering::SeqCst) {
            Err(UPDATING_REFUSED.to_string())
        } else {
            Ok(())
        }
    }

    /// Closes the gate when the app is idle at once and still idle after
    /// `settle`; else reopens it (when this call closed it) and returns the
    /// reason. A gate already closed is refused with `UPDATING_REFUSED`, so only
    /// one `Closed` exists at a time and its drop never reopens another's close.
    pub fn close(&self, read: impl Fn() -> Activity, settle: Duration) -> Result<Closed<'_>, String> {
        if let Some(reason) = waiting_reason(&read()) {
            return Err(reason);
        }
        if self.0.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(UPDATING_REFUSED.to_string());
        }
        std::thread::sleep(settle);
        if let Some(reason) = waiting_reason(&read()) {
            self.0.store(false, Ordering::SeqCst);
            return Err(reason);
        }
        Ok(Closed { gate: self, kept: false })
    }
}

/// A closed gate. Dropping it reopens the gate unless [`Closed::keep`] was called.
pub struct Closed<'a> {
    gate: &'a Gate,
    kept: bool,
}

impl Closed<'_> {
    /// The app is restarting: the gate stays closed until the process ends.
    pub fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.gate.0.store(false, Ordering::SeqCst);
        }
    }
}

/// The app's one gate. Production closes it through `GATE.close(..)`; no test does.
pub static GATE: Gate = Gate::new();

/// [`GATE`]'s refusal: Ok while open, `Err(UPDATING_REFUSED)` while an update installs.
pub fn refuse() -> Result<(), String> {
    GATE.refuse()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Instant;

    const IDLE: Activity = Activity { busy_jobs: 0, session_active: false, build_runs: 0, roadmap_job: false, chat_turns: 0 };
    const BUSY: Activity = Activity { busy_jobs: 1, ..IDLE };

    #[test]
    fn idle_activity_has_no_reason() {
        assert_eq!(waiting_reason(&IDLE), None);
        assert_eq!(waiting_reason(&Activity::default()), None);
    }

    #[test]
    fn each_kind_of_activity_blocks() {
        let want = Some("Waits for the current work to finish".to_string());
        for a in [
            Activity { busy_jobs: 1, ..IDLE },
            Activity { session_active: true, ..IDLE },
            Activity { build_runs: 1, ..IDLE },
            Activity { roadmap_job: true, ..IDLE },
            Activity { chat_turns: 1, ..IDLE },
        ] {
            assert_eq!(waiting_reason(&a), want, "{a:?}");
        }
    }

    #[test]
    fn close_when_idle_keeps_gate_closed_until_drop() {
        let gate = Gate::new();
        assert_eq!(gate.refuse(), Ok(()));
        let closed = gate.close(|| IDLE, Duration::ZERO).expect("idle closes");
        assert_eq!(gate.refuse(), Err(UPDATING_REFUSED.to_string()));
        drop(closed);
    }

    #[test]
    fn dropping_the_closed_gate_reopens_it() {
        let gate = Gate::new();
        drop(gate.close(|| IDLE, Duration::ZERO).unwrap());
        assert_eq!(gate.refuse(), Ok(()));

        gate.close(|| IDLE, Duration::ZERO).unwrap().keep();
        assert_eq!(gate.refuse(), Err(UPDATING_REFUSED.to_string()));
    }

    #[test]
    fn close_refuses_when_work_appears_during_settle() {
        let gate = Gate::new();
        let calls = Cell::new(0);
        let reader = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                IDLE
            } else {
                BUSY
            }
        };
        let got = gate.close(reader, Duration::from_millis(10));
        assert_eq!(got.err(), Some("Waits for the current work to finish".to_string()));
        assert_eq!(calls.get(), 2);
        assert_eq!(gate.refuse(), Ok(()));
    }

    #[test]
    fn close_refuses_at_once_when_busy() {
        let gate = Gate::new();
        let calls = Cell::new(0);
        let started = Instant::now();
        let got = gate.close(
            || {
                calls.set(calls.get() + 1);
                BUSY
            },
            Duration::from_secs(5),
        );
        assert_eq!(got.err(), Some("Waits for the current work to finish".to_string()));
        assert!(started.elapsed() < Duration::from_secs(1), "no settle wait when busy at once");
        assert_eq!(calls.get(), 1);
        assert_eq!(gate.refuse(), Ok(()));
    }

    /// The gate is closed while `close` waits out the settle, so a start during
    /// that window is refused.
    #[test]
    fn the_gate_is_closed_during_settle() {
        let gate = Gate::new();
        let seen = Cell::new(None);
        let calls = Cell::new(0);
        let closed = gate.close(
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    seen.set(Some(gate.refuse()));
                }
                IDLE
            },
            Duration::ZERO,
        );
        assert!(closed.is_ok());
        assert_eq!(seen.take(), Some(Err(UPDATING_REFUSED.to_string())));
    }

    /// Only one `Closed` at a time: a second close is refused and the first
    /// close's gate stays closed.
    #[test]
    fn a_second_close_is_refused_while_closed() {
        let gate = Gate::new();
        let first = gate.close(|| IDLE, Duration::ZERO).unwrap();
        assert_eq!(gate.close(|| IDLE, Duration::ZERO).err(), Some(UPDATING_REFUSED.to_string()));
        assert_eq!(gate.refuse(), Err(UPDATING_REFUSED.to_string()));
        drop(first);
        assert_eq!(gate.refuse(), Ok(()));
    }

    /// The app's gate starts open, and the free `refuse` reads it. No test closes `GATE`.
    #[test]
    fn the_apps_gate_starts_open() {
        assert_eq!(refuse(), Ok(()));
        let src = include_str!("update_gate.rs");
        let tests = &src[src.find("mod tests").unwrap()..];
        assert!(!tests.contains(&format!("{}.close(", "GATE")), "a test closes the app's gate");
    }
}
