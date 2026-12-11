//! Async Trello import lifecycle state. Holds the single active import's live
//! snapshot (streamed to the UI and returned by `get_import_status`), a cancel
//! flag, and a kill handle for the in-flight engine child. Mirrors
//! `runtime::RunRegistry`. Clone the handle (`clone_handle`) to share it.

use crate::engine::KillHandle;
use serde::Serialize;
use std::sync::{Arc, Mutex};

/// A per-import progress snapshot, streamed on the `trello-import-progress`
/// channel and returned by `get_import_status`. snake_case fields match the
/// `AgentEvent` convention. `kind` is "progress" | "done" | "cancelled" | "error".
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct TrelloImportEvent {
    pub import_id: String,
    pub kind: String,
    pub total: u32,
    pub processed: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_card: Option<String>,
    pub imported: u32,
    pub skipped: u32,
    pub enhanced: u32,
    pub flagged: u32,
    pub fell_back: u32,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TrelloImportEvent {
    pub fn new(import_id: &str, total: u32) -> Self {
        TrelloImportEvent {
            import_id: import_id.into(),
            kind: "progress".into(),
            total,
            processed: 0,
            current_card: None,
            imported: 0,
            skipped: 0,
            enhanced: 0,
            flagged: 0,
            fell_back: 0,
            errors: Vec::new(),
            error: None,
        }
    }
}

struct ActiveImport {
    event: TrelloImportEvent,
    cancelled: bool,
    kill: Option<KillHandle>,
}

struct RegState {
    next: u64,
    active: Option<ActiveImport>,
}

/// Tracks the single in-flight import: its live snapshot, a cancel flag, and the
/// kill handle for the running engine child. `Arc<Mutex<…>>` inside so a
/// background thread and command handlers share one instance.
pub struct ImportRegistry {
    inner: Arc<Mutex<RegState>>,
}

impl ImportRegistry {
    pub fn new() -> Self {
        ImportRegistry { inner: Arc::new(Mutex::new(RegState { next: 1, active: None })) }
    }

    pub fn clone_handle(&self) -> ImportRegistry {
        ImportRegistry { inner: self.inner.clone() }
    }

    /// Reserve the single import slot. Errors if one is already running.
    pub fn start(&self, total: u32) -> Result<String, String> {
        let mut s = self.inner.lock().map_err(|e| e.to_string())?;
        if s.active.is_some() {
            return Err("an import is already running".into());
        }
        let id = format!("import-{}", s.next);
        s.next += 1;
        s.active = Some(ActiveImport {
            event: TrelloImportEvent::new(&id, total),
            cancelled: false,
            kill: None,
        });
        Ok(id)
    }

    pub fn snapshot(&self) -> Option<TrelloImportEvent> {
        let s = self.inner.lock().ok()?;
        s.active.as_ref().map(|a| a.event.clone())
    }

    /// Store the latest snapshot (called by the loop's emit sink).
    pub fn publish(&self, ev: TrelloImportEvent) {
        if let Ok(mut s) = self.inner.lock() {
            if let Some(a) = s.active.as_mut() {
                if a.event.import_id == ev.import_id {
                    a.event = ev;
                }
            }
        }
    }

    /// Register the in-flight child's kill handle. If a cancel already landed,
    /// kill it immediately (the race `RunRegistry` also handles).
    /// The kill (`engine::kill_run`, after this registry's lock is let go) runs on the import's
    /// own thread, which is the caller here.
    pub fn set_kill(&self, import_id: &str, kill: KillHandle) {
        let kill_now = match self.inner.lock() {
            Ok(mut s) => match s.active.as_mut() {
                Some(a) if a.event.import_id == import_id => {
                    a.kill = Some(kill.clone());
                    a.cancelled
                }
                _ => false,
            },
            Err(_) => false,
        };
        if kill_now {
            crate::engine::kill_run(&kill);
        }
    }

    /// Marks the import cancelled under the lock and hands back its engine's kill handle, to be
    /// killed after the lock is let go.
    fn mark_cancelled(&self, import_id: &str) -> Vec<KillHandle> {
        let Ok(mut s) = self.inner.lock() else { return Vec::new() };
        match s.active.as_mut() {
            Some(a) if a.event.import_id == import_id => {
                a.cancelled = true;
                a.kill.clone().into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    /// Cancels the import and ends its engine child through `engine::kill_run` (its whole
    /// group; an `agy` child gets its TERM and grace first), returning once it has ended. The
    /// quit uses it.
    pub fn cancel(&self, import_id: &str) {
        crate::engine::kill_runs(&self.mark_cancelled(import_id));
    }

    /// [`Self::cancel`] for the user's Cancel: the kill runs on a thread of its own, so the
    /// command returns at once.
    pub fn cancel_in_background(&self, import_id: &str) {
        crate::engine::kill_runs_later(self.mark_cancelled(import_id));
    }

    pub fn is_cancelled(&self, import_id: &str) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|s| s.active.as_ref().map(|a| a.event.import_id == import_id && a.cancelled))
            .unwrap_or(false)
    }

    pub fn finish(&self, import_id: &str) {
        if let Ok(mut s) = self.inner.lock() {
            if s.active.as_ref().map(|a| a.event.import_id == import_id).unwrap_or(false) {
                s.active = None;
            }
        }
    }
}

impl Default for ImportRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_rejects_a_second_active_import() {
        let reg = ImportRegistry::new();
        let id = reg.start(5).unwrap();
        assert_eq!(id, "import-1");
        assert!(reg.start(3).is_err(), "second concurrent import must be rejected");
        reg.finish(&id);
        // After finishing, a new import can start (and gets a fresh id).
        assert_eq!(reg.start(2).unwrap(), "import-2");
    }

    #[test]
    fn snapshot_reflects_latest_publish() {
        let reg = ImportRegistry::new();
        let _id = reg.start(4).unwrap();
        let mut ev = reg.snapshot().unwrap();
        assert_eq!(ev.processed, 0);
        ev.processed = 3;
        ev.imported = 3;
        reg.publish(ev);
        let got = reg.snapshot().unwrap();
        assert_eq!(got.processed, 3);
        assert_eq!(got.imported, 3);
    }

    #[test]
    fn cancel_sets_flag_and_set_kill_after_cancel_kills_immediately() {
        let reg = ImportRegistry::new();
        let id = reg.start(1).unwrap();
        reg.cancel(&id);
        assert!(reg.is_cancelled(&id));
        // A kill handle registered AFTER the cancel must be killed at once: through
        // `engine::kill_run`, which kills and reaps it and takes it out of the handle (the
        // run loop then reports the cancel).
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let kh: KillHandle = Arc::new(Mutex::new(Some(child)));
        reg.set_kill(&id, kh.clone());
        assert!(kh.lock().unwrap().is_none(), "child registered after cancel should be killed and reaped");
    }

    /// R18: a cancel ends the engine through `engine::kill_run`: its whole group (a tool
    /// child included), and an `agy` child gets its TERM first and its grace. The app's
    /// Cancel returns at once (R16); the quit's cancel returns once the child has ended.
    #[cfg(unix)]
    #[test]
    fn cancel_ends_the_engine_through_kill_run() {
        let grace = crate::engine::AGY_TERM_GRACE + std::time::Duration::from_secs(3);
        // A plain engine: its group is SIGKILLed at once, the tool child with it.
        let reg = ImportRegistry::new();
        let id = reg.start(1).unwrap();
        let run = crate::engine::TermIgnoringAgy::start("94.84");
        crate::engine::unregister_agy_pid(run.handle.lock().unwrap().as_ref().unwrap().id());
        reg.set_kill(&id, run.handle.clone());
        let start = std::time::Instant::now();
        reg.cancel(&id);
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
        assert!(run.ended_within(std::time::Duration::from_secs(5)), "the group was not killed");
        // An `agy` engine that ignores the TERM, from the app: back at once, ended after the grace.
        let reg = ImportRegistry::new();
        let id = reg.start(1).unwrap();
        let run = crate::engine::TermIgnoringAgy::start("94.85");
        reg.set_kill(&id, run.handle.clone());
        let start = std::time::Instant::now();
        reg.cancel_in_background(&id);
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
        assert!(reg.is_cancelled(&id));
        assert!(run.ended_within(grace), "the agy import was never ended");
    }

    #[test]
    fn is_cancelled_false_for_unknown_or_uncancelled() {
        let reg = ImportRegistry::new();
        let id = reg.start(1).unwrap();
        assert!(!reg.is_cancelled(&id));
        assert!(!reg.is_cancelled("import-999"));
    }
}
