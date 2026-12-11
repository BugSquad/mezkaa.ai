//! The tracker of short jobs behind the app-wide "working" line. A job takes a
//! `BusyGuard` from `Busy::start`; the guard removes its entry when it is
//! dropped (a return, an error or a panic), so no entry outlives its job.
//! Every change copies the list, releases the lock and only then emits; a
//! failed emit is ignored. The tracker never blocks a job and takes no other
//! lock while it holds its own.

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum BusyKind {
    Roadmap,
    Tickets,
    Chat,
    PrCheck,
    Trello,
    Brief,
    /// The writing run of an idea's brief (a General chat: no project).
    IdeaBrief,
    SignIn,
    Install,
    /// A chat's web lookup (its research run), before its follow-up reply.
    WebLookup,
    /// The summary queue's worker writing PR descriptions, one drain.
    PrSummary,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct BusyJob {
    pub id: u64,
    pub kind: BusyKind,
    pub text: String,
    /// (done, total) of a job that counts its work, as `[done, total]` or null.
    pub progress: Option<(u32, u32)>,
}

/// The list with a sequence number taken under the lock, so a reader can drop
/// a snapshot older than the one it already applied.
#[derive(Serialize, Clone, Debug)]
pub struct BusySnapshot {
    pub seq: u64,
    pub jobs: Vec<BusyJob>,
}

type Emit = Box<dyn Fn(&BusySnapshot) + Send + Sync>;

pub struct Busy {
    state: Mutex<(u64, Vec<BusyJob>)>,
    next: AtomicU64,
    emit: Emit,
}

/// Removes its entry on drop.
pub struct BusyGuard {
    busy: Arc<Busy>,
    id: u64,
}

impl Busy {
    pub fn new(emit: Emit) -> Busy {
        Busy { state: Mutex::new((0, Vec::new())), next: AtomicU64::new(1), emit }
    }

    pub fn start(self: &Arc<Self>, kind: BusyKind, text: String) -> BusyGuard {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let snapshot = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.0 += 1;
            st.1.push(BusyJob { id, kind, text, progress: None });
            BusySnapshot { seq: st.0, jobs: st.1.clone() }
        };
        (self.emit)(&snapshot);
        BusyGuard { busy: Arc::clone(self), id }
    }

    pub fn snapshot(&self) -> BusySnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        BusySnapshot { seq: st.0, jobs: st.1.clone() }
    }

    #[cfg(test)]
    pub fn list(&self) -> Vec<BusyJob> {
        self.snapshot().jobs
    }

    /// Sets a job's progress; an entry already gone or already at this value changes
    /// nothing and emits nothing. Copy under the lock, release, then emit.
    fn set_progress(&self, id: u64, done: u32, total: u32) {
        let snapshot = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(i) = st.1.iter().position(|j| j.id == id) else { return };
            if st.1[i].progress == Some((done, total)) {
                return;
            }
            st.1[i].progress = Some((done, total));
            st.0 += 1;
            BusySnapshot { seq: st.0, jobs: st.1.clone() }
        };
        (self.emit)(&snapshot);
    }

    fn remove(&self, id: u64) {
        let snapshot = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.0 += 1;
            st.1.retain(|j| j.id != id);
            BusySnapshot { seq: st.0, jobs: st.1.clone() }
        };
        (self.emit)(&snapshot);
    }
}

impl BusyGuard {
    /// Updates this job's own entry (done of total) and tells the window.
    #[cfg_attr(not(test), allow(dead_code))] // the app sets it through `progress_handle`
    pub fn set_progress(&self, done: u32, total: u32) {
        self.busy.set_progress(self.id, done, total);
    }

    /// A handle that sets this entry's progress from the job's thread. It never
    /// adds an entry back: once the guard is dropped it does nothing.
    pub fn progress_handle(&self) -> Arc<dyn Fn(u32, u32) + Send + Sync> {
        let (busy, id) = (Arc::clone(&self.busy), self.id);
        Arc::new(move |done, total| busy.set_progress(id, done, total))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.busy.remove(self.id);
    }
}

/// The hover text of a job; `name` is the project, component or tool.
pub fn text(kind: BusyKind, name: Option<&str>) -> String {
    let (base, suffix) = match kind {
        BusyKind::Roadmap => ("Generating the roadmap", true),
        BusyKind::Tickets => ("Writing tickets", true),
        BusyKind::Chat => ("Mohawer is replying", true),
        BusyKind::PrCheck => ("Checking pull requests", true),
        BusyKind::Trello => ("Importing from Trello", true),
        BusyKind::Brief => ("Writing the project brief", true),
        BusyKind::IdeaBrief => ("Writing the idea brief", false),
        BusyKind::SignIn => ("Checking engine sign-in", false),
        BusyKind::Install => ("Installing", false),
        BusyKind::WebLookup => ("Looking it up on the web", true),
        BusyKind::PrSummary => ("Writing PR descriptions", false),
    };
    match (kind, name) {
        (BusyKind::Install, Some(n)) => format!("{base} {n}"),
        (_, Some(n)) if suffix => format!("{base} · {n}"),
        _ => base.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Log = Arc<Mutex<Vec<BusySnapshot>>>;

    fn recording() -> (Arc<Busy>, Log) {
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let busy = Arc::new(Busy::new(Box::new(move |jobs| l.lock().unwrap().push(jobs.clone()))));
        (busy, log)
    }

    fn last(log: &Log) -> Vec<BusyJob> {
        log.lock().unwrap().last().cloned().unwrap().jobs
    }

    #[test]
    fn start_lists_and_emits() {
        let (busy, log) = recording();
        let _g = busy.start(BusyKind::Roadmap, "x".into());
        assert_eq!(busy.list().len(), 1);
        assert_eq!(last(&log), busy.list());
        assert_eq!(last(&log)[0].text, "x");
    }

    #[test]
    fn guard_drop_removes_and_emits() {
        let (busy, log) = recording();
        let g = busy.start(BusyKind::Roadmap, "x".into());
        drop(g);
        assert!(busy.list().is_empty());
        assert!(last(&log).is_empty());
    }

    fn fails_early(busy: &Arc<Busy>) -> Result<(), String> {
        let _g = busy.start(BusyKind::Trello, "x".into());
        Err("refused".into())
    }

    #[test]
    fn guard_dropped_on_early_return_removes_entry() {
        let (busy, _log) = recording();
        assert!(fails_early(&busy).is_err());
        assert!(busy.list().is_empty());
    }

    #[test]
    fn guard_dropped_by_panic_removes_entry() {
        let (busy, _log) = recording();
        let g = busy.start(BusyKind::Brief, "x".into());
        let h = std::thread::spawn(move || {
            let _g = g;
            panic!("job failed");
        });
        assert!(h.join().is_err());
        assert!(busy.list().is_empty());
    }

    #[test]
    fn two_entries_of_one_kind_are_both_kept() {
        let (busy, _log) = recording();
        let a = busy.start(BusyKind::Chat, "a".into());
        let _b = busy.start(BusyKind::Chat, "a".into());
        assert_eq!(busy.list().len(), 2);
        drop(a);
        assert_eq!(busy.list().len(), 1);
    }

    #[test]
    fn emit_is_called_without_the_lock_held() {
        let slot: Arc<Mutex<Option<Arc<Busy>>>> = Arc::new(Mutex::new(None));
        let s = slot.clone();
        let busy = Arc::new(Busy::new(Box::new(move |_| {
            if let Some(b) = s.lock().unwrap().as_ref() {
                let _ = b.list();
            }
        })));
        *slot.lock().unwrap() = Some(busy.clone());
        let g = busy.start(BusyKind::Chat, "x".into());
        drop(g);
        assert!(busy.list().is_empty());
        *slot.lock().unwrap() = None;
    }

    #[test]
    fn seq_grows_with_every_change() {
        let (busy, log) = recording();
        let a = busy.start(BusyKind::Chat, "a".into());
        let _b = busy.start(BusyKind::Chat, "b".into());
        drop(a);
        let seqs: Vec<u64> = log.lock().unwrap().iter().map(|s| s.seq).collect();
        assert_eq!(seqs.len(), 3);
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(busy.snapshot().seq, *seqs.last().unwrap());
    }

    #[test]
    fn texts_are_exact() {
        assert_eq!(text(BusyKind::Tickets, Some("Tidepool")), "Writing tickets · Tidepool");
        assert_eq!(text(BusyKind::Chat, None), "Mohawer is replying");
        assert_eq!(text(BusyKind::SignIn, None), "Checking engine sign-in");
        assert_eq!(text(BusyKind::Install, Some("maestro")), "Installing maestro");
        assert_eq!(text(BusyKind::Roadmap, Some("P")), "Generating the roadmap · P");
        assert_eq!(text(BusyKind::PrCheck, Some("P")), "Checking pull requests · P");
        assert_eq!(text(BusyKind::Trello, Some("C")), "Importing from Trello · C");
        assert_eq!(text(BusyKind::Brief, Some("C")), "Writing the project brief · C");
        // Not per-project: a General chat's idea has no project yet.
        assert_eq!(text(BusyKind::IdeaBrief, None), "Writing the idea brief");
        assert_eq!(text(BusyKind::IdeaBrief, Some("P")), "Writing the idea brief");
        assert_eq!(text(BusyKind::WebLookup, Some("Tidepool")), "Looking it up on the web · Tidepool");
        assert_eq!(text(BusyKind::WebLookup, None), "Looking it up on the web");
        assert_eq!(serde_json::to_value(BusyKind::WebLookup).unwrap(), serde_json::json!("web_lookup"));
        assert_eq!(text(BusyKind::PrSummary, Some("P")), "Writing PR descriptions");
        assert_eq!(serde_json::to_value(BusyKind::PrSummary).unwrap(), serde_json::json!("pr_summary"));
    }

    #[test]
    fn set_progress_updates_own_entry_and_emits() {
        let (busy, log) = recording();
        let a = busy.start(BusyKind::Tickets, "a".into());
        let _b = busy.start(BusyKind::Tickets, "b".into());
        let before = log.lock().unwrap().len();
        a.set_progress(0, 12);
        assert_eq!(log.lock().unwrap().len(), before + 1);
        let jobs = last(&log);
        assert_eq!(jobs[0].progress, Some((0, 12)));
        assert_eq!(jobs[1].progress, None);
        a.set_progress(5, 12);
        assert_eq!(busy.list()[0].progress, Some((5, 12)));
    }

    #[test]
    fn the_same_progress_again_emits_nothing() {
        let (busy, log) = recording();
        let a = busy.start(BusyKind::Tickets, "a".into());
        a.set_progress(1, 2);
        let n = log.lock().unwrap().len();
        let seq = busy.snapshot().seq;
        a.set_progress(1, 2);
        assert_eq!(log.lock().unwrap().len(), n);
        assert_eq!(busy.snapshot().seq, seq);
    }

    #[test]
    fn a_handle_after_the_guard_is_gone_adds_nothing() {
        let (busy, log) = recording();
        let a = busy.start(BusyKind::Tickets, "a".into());
        let h = a.progress_handle();
        h(1, 3);
        assert_eq!(busy.list()[0].progress, Some((1, 3)));
        drop(a);
        let n = log.lock().unwrap().len();
        h(2, 3);
        assert!(busy.list().is_empty());
        assert_eq!(log.lock().unwrap().len(), n);
    }

    #[test]
    fn set_progress_emits_without_the_lock_held() {
        let slot: Arc<Mutex<Option<Arc<Busy>>>> = Arc::new(Mutex::new(None));
        let s = slot.clone();
        let busy = Arc::new(Busy::new(Box::new(move |_| {
            if let Some(b) = s.lock().unwrap().as_ref() {
                let _ = b.list();
            }
        })));
        *slot.lock().unwrap() = Some(busy.clone());
        let g = busy.start(BusyKind::Tickets, "x".into());
        g.set_progress(1, 2);
        drop(g);
        *slot.lock().unwrap() = None;
    }

    #[test]
    fn progress_serialises_as_a_pair_or_null() {
        let (busy, _log) = recording();
        let g = busy.start(BusyKind::Tickets, "x".into());
        let v = serde_json::to_value(&busy.list()[0]).unwrap();
        assert!(v["progress"].is_null());
        g.set_progress(5, 12);
        let v = serde_json::to_value(&busy.list()[0]).unwrap();
        assert_eq!(v["progress"], serde_json::json!([5, 12]));
    }

    #[test]
    fn kind_serialises_snake_case() {
        assert_eq!(serde_json::to_string(&BusyKind::PrCheck).unwrap(), "\"pr_check\"");
        assert_eq!(serde_json::to_string(&BusyKind::SignIn).unwrap(), "\"sign_in\"");
    }
}
