//! Pure recovery policy (Part 1B keep-alive): given how a worker run ended and
//! the story step's retry state, decide what happens next. No I/O; the caller
//! applies the decision and the budget change via [`charge`].

use crate::config::KeepAlive;
use crate::outcome::{RateLimitInfo, WorkerOutcome};

/// A story step that runs a worker. `Consult` is a read-only call of the
/// AI Orchestrator about a blocker (Part 1C).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Step { Author, Fix, Review, Resolve, Consult }

/// Retry budget spent on one story step; reset when the step completes.
/// `login_rechecked`: a login probe for this step already passed, so a repeat
/// `AuthFailure` is not a login problem a recheck can fix (it parks).
/// `offline_waits`: `Offline` results in a row on this step; it picks the
/// next offline wait and resets on any other outcome.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RetryState { pub restarts: u32, pub switches: u32, pub login_rechecked: bool, pub offline_waits: u32 }

/// What to do after a failed worker run.
#[derive(Clone, Debug, PartialEq)]
pub enum Recovery {
    /// Consumes one restart.
    RetrySame { continuation: String },
    /// Consumes one switch (a rate-limit or auth switch is free).
    SwitchEngine { continuation: String },
    /// Consumes nothing.
    WaitUntil { until: u64, reason: String },
    /// Re-probe the engine's login; consumes nothing. Once per step: a
    /// repeat `AuthFailure` after a passing probe parks (`RetryState::login_rechecked`).
    RecheckEngine,
    Park { reason: String },
    /// A cancel: back to `ready` for the next session.
    Requeue,
}

/// Decide the recovery for a failed run. `other_engine` says another selected
/// engine is available; `now` is Unix seconds.
pub fn recover(outcome: &WorkerOutcome, st: &RetryState, other_engine: bool, now: u64, ka: &KeepAlive) -> Recovery {
    use WorkerOutcome as W;
    match outcome {
        W::RateLimited { resets_at } => {
            if other_engine {
                Recovery::SwitchEngine { continuation: restart_note(outcome) }
            } else {
                let until = resets_at.map(|t| t.saturating_add(60)).unwrap_or(now + u64::from(ka.rate_limit_backoff_mins) * 60);
                Recovery::WaitUntil { until, reason: outcome.label() }
            }
        }
        W::AuthFailure { .. } => {
            if other_engine {
                Recovery::SwitchEngine { continuation: restart_note(outcome) }
            } else if st.login_rechecked {
                // I2: the login probe already passed for this step, so another
                // recheck would only loop (fail, pause, probe, retry) for free.
                Recovery::Park { reason: "auth failure persists although the login probe passes".into() }
            } else {
                Recovery::RecheckEngine
            }
        }
        // Not the project's problem: wait it out, spending no restart and no
        // switch, and never park. Network loss is machine-wide, and a
        // provider outage pauses that engine in the fleet (`Fleet::record`).
        W::Offline { .. } => {
            Recovery::WaitUntil { until: now.saturating_add(offline_wait_mins(st, ka) * 60), reason: outcome.label() }
        }
        W::Stalled { .. } | W::Timeout | W::Crashed { .. } | W::ContextExhausted | W::TurnLimit => {
            if st.restarts < ka.max_restarts {
                Recovery::RetrySame { continuation: restart_note(outcome) }
            } else if other_engine && st.switches < ka.max_engine_switches {
                Recovery::SwitchEngine { continuation: restart_note(outcome) }
            } else {
                Recovery::Park { reason: format!("{} after {} restarts", outcome.label(), st.restarts) }
            }
        }
        W::PermissionDenied { .. } | W::HookBlocked { .. } => Recovery::Park { reason: outcome.label() },
        W::Cancelled => Recovery::Requeue,
        W::Completed => {
            debug_assert!(false, "recover() is never given {outcome:?}");
            Recovery::Requeue
        }
    }
}

/// The offline waits of one story step, in minutes: the first, second and
/// third wait, then every later one (capped by `offline_backoff_max_mins`).
const OFFLINE_BACKOFF_MINS: [u64; 4] = [2, 5, 10, 15];

/// How long the next offline wait of a step that has waited
/// `st.offline_waits` times lasts: at least a minute, so a zero cap never spins.
fn offline_wait_mins(st: &RetryState, ka: &KeepAlive) -> u64 {
    let i = (st.offline_waits as usize).min(OFFLINE_BACKOFF_MINS.len() - 1);
    OFFLINE_BACKOFF_MINS[i].min(u64::from(ka.offline_backoff_max_mins)).max(1)
}

/// How long the fleet pauses an engine after an `Offline` run.
const OFFLINE_PAUSE_SECS: u64 = 5 * 60;

/// The continuation text handed to the next attempt.
pub fn restart_note(outcome: &WorkerOutcome) -> String {
    restart_note_for(&outcome.label())
}

/// [`restart_note`] for a step that stopped because of `why` (an outcome's
/// label, or a blocker the Orchestrator cleared).
pub fn restart_note_for(why: &str) -> String {
    format!(
        "A previous attempt at this step stopped: {why}. Its work is still in this worktree: commits on the branch plus any uncommitted changes. Check `git status` and `git log` first, then continue from where it stopped. Do not start over."
    )
}

/// The note a step re-run after a grant gets when the run before it
/// completed but the sandbox refused its write to `refused` (Task 20):
/// `granted` is now writable, the work is committed, and the verification
/// that needed the write must run for real.
pub fn granted_rerun_note(refused: &str, granted: &str) -> String {
    format!(
        "A previous attempt at this step finished, but the sandbox refused its write to {refused}. {granted} is now writable. Its work is already committed on this branch: check `git log` first. Now re-run the verification (the tests or build) that needed that write, and fix anything it shows. Do not start over, and do not work around the write."
    )
}

/// Earlier work found on a story branch: what [`resume_prior_work_note`] tells
/// a fresh author run about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorWork {
    /// Non-merge commits of earlier runs (1 when the history cannot say).
    pub commits: usize,
    /// Short sha of the newest of them.
    pub newest_sha: String,
    /// Subject of the newest of them.
    pub newest_subject: String,
    /// True when the newest is a stopped run's `WIP(..) unfinished: <story>`.
    pub unfinished: bool,
}

/// "1 commit" / "N commits".
fn commit_count(n: usize) -> String {
    if n == 1 { "1 commit".into() } else { format!("{n} commits") }
}

/// The prompt note for a fresh author run whose story branch already carries
/// earlier work. `found` is one `(label, work, base)` per component holding
/// such work (`label` is the component name, empty for a single-component
/// story; `base` is the commit or branch the story started from, empty when
/// unknown). Empty `found` gives an empty note. One combined note covers
/// every component. When every entry is a stopped run's unfinished commit the
/// note says the run "was stopped before it finished"; otherwise it says an
/// earlier run did work and the story is back at Ready.
pub fn resume_prior_work_note(found: &[(String, PriorWork, String)]) -> String {
    if found.is_empty() {
        return String::new();
    }
    let mut n = if found.iter().all(|f| f.1.unfinished) {
        String::from("\n\nA previous run of this story was stopped before it finished. Its partial work is already on this branch:")
    } else if let [(_, w, _)] = found {
        format!(
            "\n\nAn earlier run of this story already did work on this branch ({}, newest {} {}), but the story is not finished: it is back at Ready. That work is already on this branch:",
            commit_count(w.commits), w.newest_sha, w.newest_subject
        )
    } else {
        String::from("\n\nAn earlier run of this story already did work on this branch, but the story is not finished: it is back at Ready. That work is already on this branch:")
    };
    for (label, w, base) in found {
        let at = if label.is_empty() { String::new() } else { format!(" in {label}") };
        let diff = if base.is_empty() { format!("`git show {}`", w.newest_sha) } else { format!("`git diff {base}..HEAD`") };
        if w.unfinished {
            n.push_str(&format!("\n- commit {} ({}){at}; see {diff}", w.newest_sha, w.newest_subject));
        } else {
            n.push_str(&format!("\n- {}, newest {} ({}){at}; see {diff}", commit_count(w.commits), w.newest_sha, w.newest_subject));
        }
    }
    n.push_str(
        "\nFirst read that work (`git log`, then the diff). Keep what is right, fix or remove what is not, and finish the story. Do not assume that work is complete or correct, and do not start over blindly.",
    );
    n
}

/// The prompt note for a fresh author run of a story whose file already said
/// `in_progress` (an imported or hand-moved card) while no story branch holds
/// earlier work of Mezkaa's (`orchestrator::fresh_in_progress`).
pub fn marked_in_progress_note() -> &'static str {
    "\n\nThis ticket was already marked in progress before Mezkaa picked it up, and Mezkaa has no earlier work of its own for it. Check what already exists in the code before you write anything."
}

/// Apply a recovery's budget cost to the step's retry state. Waits, rechecks
/// and rate-limit or auth switches are free. An `Offline` run counts one more
/// offline wait (the next one is longer); any other outcome resets the count.
pub fn charge(st: &mut RetryState, r: &Recovery, outcome: &WorkerOutcome) {
    st.offline_waits = match outcome {
        WorkerOutcome::Offline { .. } => st.offline_waits.saturating_add(1),
        _ => 0,
    };
    match r {
        Recovery::RetrySame { .. } => st.restarts += 1,
        Recovery::SwitchEngine { .. }
            if !matches!(outcome, WorkerOutcome::RateLimited { .. } | WorkerOutcome::AuthFailure { .. }) =>
        {
            st.switches += 1
        }
        _ => {}
    }
}

#[derive(Clone, Debug)]
struct Pause { until: Option<u64>, reason: String }

/// An engine that has only gone `Offline` since `since` (Unix seconds);
/// `reason` is its latest offline label.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineSince { pub since: u64, pub reason: String }

/// Latest rate-limit reading; `reset` is its effective expiry (None until
/// `parallel_cap`/`usable_at` resolve it against `rate_limit_backoff_mins`).
#[derive(Clone, Debug)]
struct Usage { utilization: f64, resets_at: Option<u64>, observed_at: u64 }

#[derive(Debug, Default)]
struct Health {
    failures: Vec<u64>,
    pause: Option<Pause>,
    usage: Option<Usage>,
    /// Set while this engine's runs have only gone `Offline`.
    offline: Option<OfflineSince>,
}

/// What usage pacing does to one engine right now (a breaker pause is separate).
/// `until` is the Unix second its usage window resets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pacing {
    Normal,
    Slowed { utilization: f64, until: u64 },
    Stopped { utilization: f64, until: u64 },
}

/// Per-engine circuit breakers and usage pacing. Pure: the caller supplies
/// `now` (Unix seconds) and feeds outcomes and rate-limit readings in.
#[derive(Default)]
pub struct Fleet {
    engines: std::collections::HashMap<String, Health>,
}

impl Fleet {
    fn health(&mut self, engine: &str) -> &mut Health { self.engines.entry(engine.to_string()).or_default() }

    /// Record a finished run. Returns `Some(reason)` when this call paused the engine.
    /// An `Offline` run pauses the engine for 5 minutes and never counts
    /// toward the crash breaker; it starts (or continues) the engine's
    /// offline streak. Any other outcome but a cancel ends that engine's
    /// streak, and a `Completed` run ends every engine's: network loss is
    /// machine-wide, so a run that got through means the outage is over.
    pub fn record(&mut self, engine: &str, outcome: &WorkerOutcome, now: u64, ka: &KeepAlive) -> Option<String> {
        use WorkerOutcome as W;
        if *outcome == W::Completed {
            for h in self.engines.values_mut() {
                h.offline = None;
            }
        }
        let h = self.health(engine);
        match outcome {
            W::Offline { .. } => {
                let since = h.offline.as_ref().map_or(now, |o| o.since);
                h.offline = Some(OfflineSince { since, reason: outcome.label() });
            }
            W::Cancelled => {}
            _ => h.offline = None,
        }
        let pause = match outcome {
            W::Offline { .. } => Pause { until: Some(now.saturating_add(OFFLINE_PAUSE_SECS)), reason: outcome.label() },
            W::Crashed { .. } | W::Stalled { .. } | W::Timeout => {
                let window = u64::from(ka.breaker_window_mins) * 60;
                h.failures.retain(|t| now.saturating_sub(*t) < window);
                h.failures.push(now);
                if h.failures.len() as u32 >= ka.breaker_failures {
                    h.failures.clear();
                    Pause {
                        until: Some(now + u64::from(ka.breaker_pause_mins) * 60),
                        reason: format!("{} failures in {} min", ka.breaker_failures, ka.breaker_window_mins),
                    }
                } else {
                    return None;
                }
            }
            W::RateLimited { resets_at } => Pause {
                until: Some(resets_at.map(|t| t.saturating_add(60)).unwrap_or(now + u64::from(ka.rate_limit_backoff_mins) * 60)),
                reason: outcome.label(),
            },
            W::AuthFailure { .. } => Pause { until: None, reason: outcome.label() },
            _ => return None,
        };
        // Keep whichever pause ends later; no end time (auth) is infinite and an
        // expired pause counts as none.
        let keeps_existing = match h.pause.as_ref().filter(|p| p.until.map_or(true, |t| now < t)) {
            None => false,
            Some(Pause { until: None, .. }) => true,
            Some(Pause { until: Some(a), .. }) => matches!(pause.until, Some(b) if b <= *a),
        };
        if keeps_existing {
            return None;
        }
        let reason = pause.reason.clone();
        h.pause = Some(pause);
        Some(reason)
    }

    /// Store the latest rate-limit reading. It applies until its most-used
    /// window resets (`usage_resets_at`), not the top-level `resets_at`.
    pub fn observe_rate_limit(&mut self, engine: &str, info: &RateLimitInfo, now: u64) {
        self.health(engine).usage =
            Some(Usage { utilization: info.utilization, resets_at: info.usage_resets_at, observed_at: now });
    }

    /// Lift an auth pause (the login probe passed).
    pub fn mark_auth_ok(&mut self, engine: &str) {
        let h = self.health(engine);
        if matches!(h.pause, Some(Pause { until: None, .. })) {
            h.pause = None;
        }
    }

    /// The earliest offline streak of any engine, if one is offline.
    pub fn offline(&self) -> Option<OfflineSince> {
        self.engines.values().filter_map(|h| h.offline.clone()).min_by_key(|o| o.since)
    }

    pub fn available(&self, engine: &str, now: u64) -> bool { self.paused(engine, now).is_none() }

    fn paused(&self, engine: &str, now: u64) -> Option<&Pause> {
        let p = self.engines.get(engine)?.pause.as_ref()?;
        match p.until {
            Some(t) if now >= t => None,
            _ => Some(p),
        }
    }

    /// The live utilization reading, dropped once its (effective) reset passes.
    fn live_usage(&self, engine: &str, now: u64, ka: &KeepAlive) -> Option<(f64, u64)> {
        let u = self.engines.get(engine)?.usage.as_ref()?;
        let reset = u.resets_at.unwrap_or(u.observed_at + u64::from(ka.rate_limit_backoff_mins) * 60);
        (now < reset).then_some((u.utilization, reset))
    }

    /// The live reading as `(utilization, reset, observed_at)`; same expiry rule
    /// as `live_usage`.
    pub fn usage_reading(&self, engine: &str, now: u64, ka: &KeepAlive) -> Option<(f64, u64, u64)> {
        let (u, reset) = self.live_usage(engine, now, ka)?;
        let observed_at = self.engines.get(engine)?.usage.as_ref()?.observed_at;
        Some((u, reset, observed_at))
    }

    pub fn parallel_cap(&self, engine: &str, configured: usize, now: u64, ka: &KeepAlive) -> usize {
        if self.paused(engine, now).is_some() {
            return 0;
        }
        match self.pacing(engine, now, ka) {
            Pacing::Stopped { .. } => 0,
            Pacing::Slowed { .. } => configured.min(1),
            Pacing::Normal => configured,
        }
    }

    /// How usage pacing treats `engine` at `now`, from its live reading and the
    /// two thresholds. Ignores breaker pauses.
    pub fn pacing(&self, engine: &str, now: u64, ka: &KeepAlive) -> Pacing {
        match self.live_usage(engine, now, ka) {
            Some((u, reset)) if u >= ka.pace_stop_at => Pacing::Stopped { utilization: u, until: reset },
            Some((u, reset)) if u >= ka.pace_slow_at => Pacing::Slowed { utilization: u, until: reset },
            _ => Pacing::Normal,
        }
    }

    /// When `engine` can start a run again: `now` when it already can, else the
    /// later of its pause end and (when pacing stopped it) its usage reset.
    /// `None` while it is paused with no end (an auth pause, until
    /// `mark_auth_ok`).
    pub fn usable_at(&self, engine: &str, now: u64, ka: &KeepAlive) -> Option<u64> {
        let paused_until = match self.paused(engine, now) {
            Some(Pause { until: None, .. }) => return None,
            Some(Pause { until: Some(t), .. }) => *t,
            None => now,
        };
        let paced_until = match self.pacing(engine, now, ka) {
            Pacing::Stopped { until, .. } => until,
            _ => now,
        };
        Some(paused_until.max(paced_until))
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Checks, ProjectConfig};
    use WorkerOutcome as W;

    fn st(restarts: u32, switches: u32) -> RetryState { RetryState { restarts, switches, ..Default::default() } }

    #[test]
    fn recover_follows_the_table() {
        let ka = KeepAlive::default();
        let now = 1_000_000;
        // RateLimited
        let rl = W::RateLimited { resets_at: Some(5000) };
        assert!(matches!(recover(&rl, &st(0, 0), true, now, &ka), Recovery::SwitchEngine { .. }));
        match recover(&rl, &st(0, 0), false, now, &ka) {
            Recovery::WaitUntil { until, .. } => assert_eq!(until, 5060),
            o => panic!("{o:?}"),
        }
        match recover(&W::RateLimited { resets_at: None }, &st(0, 0), false, now, &ka) {
            Recovery::WaitUntil { until, .. } => assert_eq!(until, now + 15 * 60),
            o => panic!("{o:?}"),
        }
        // AuthFailure
        let auth = W::AuthFailure { detail: "x".into() };
        assert!(matches!(recover(&auth, &st(0, 0), true, now, &ka), Recovery::SwitchEngine { .. }));
        assert_eq!(recover(&auth, &st(0, 0), false, now, &ka), Recovery::RecheckEngine);
        // Restartable outcomes
        let restartable = [
            W::Stalled { silent_secs: 1500 }, W::Timeout, W::Crashed { detail: "boom".into() },
            W::ContextExhausted, W::TurnLimit,
        ];
        for o in &restartable {
            match recover(o, &st(0, 0), false, now, &ka) {
                Recovery::RetrySame { continuation } => assert_eq!(continuation, restart_note(o)),
                r => panic!("{o:?}: {r:?}"),
            }
            assert!(matches!(recover(o, &st(1, 0), false, now, &ka), Recovery::RetrySame { .. }));
            assert!(matches!(recover(o, &st(2, 0), true, now, &ka), Recovery::SwitchEngine { .. }));
            assert!(matches!(recover(o, &st(2, 1), true, now, &ka), Recovery::Park { .. }));
        }
        match recover(&W::Stalled { silent_secs: 1500 }, &st(2, 0), false, now, &ka) {
            Recovery::Park { reason } => assert_eq!(reason, "stalled (no output for 25 min) after 2 restarts"),
            o => panic!("{o:?}"),
        }
        // Blocked: park straight away, naming the denial or hook.
        match recover(&W::PermissionDenied { detail: "Bash".into() }, &st(0, 0), true, now, &ka) {
            Recovery::Park { reason } => assert!(reason.contains("Bash"), "{reason}"),
            o => panic!("{o:?}"),
        }
        match recover(&W::HookBlocked { detail: "PreToolUse:guard: no rm".into() }, &st(0, 0), true, now, &ka) {
            Recovery::Park { reason } => assert!(reason.contains("guard"), "{reason}"),
            o => panic!("{o:?}"),
        }
        assert_eq!(recover(&W::Cancelled, &st(0, 0), true, now, &ka), Recovery::Requeue);
    }

    #[test]
    fn auth_failure_after_a_passing_recheck_parks() {
        // I2: a login probe that passed does not make a repeat AuthFailure on
        // the same step free again: the second one parks instead of rechecking.
        let ka = KeepAlive::default();
        let auth = W::AuthFailure { detail: "401".into() };
        let rechecked = RetryState { login_rechecked: true, ..st(0, 0) };
        match recover(&auth, &rechecked, false, 0, &ka) {
            Recovery::Park { reason } => {
                assert_eq!(reason, "auth failure persists although the login probe passes")
            }
            o => panic!("{o:?}"),
        }
        // Another engine can still take the step over: a switch, as before.
        assert!(matches!(recover(&auth, &rechecked, true, 0, &ka), Recovery::SwitchEngine { .. }));
        // A step that never rechecked still rechecks once.
        assert_eq!(recover(&auth, &st(0, 0), false, 0, &ka), Recovery::RecheckEngine);
    }

    #[test]
    fn far_future_reset_times_saturate() {
        // #17: a hostile or garbled resets_at never overflows `+ 60`.
        let ka = KeepAlive::default();
        let rl = W::RateLimited { resets_at: Some(u64::MAX - 10) };
        match recover(&rl, &st(0, 0), false, 0, &ka) {
            Recovery::WaitUntil { until, .. } => assert_eq!(until, u64::MAX),
            o => panic!("{o:?}"),
        }
        let mut f = Fleet::default();
        assert!(f.record("claude", &rl, 0, &ka).is_some());
        assert!(!f.available("claude", u64::MAX - 1));
    }

    fn pw(commits: usize, sha: &str, subject: &str, unfinished: bool) -> PriorWork {
        PriorWork { commits, newest_sha: sha.into(), newest_subject: subject.into(), unfinished }
    }

    #[test]
    fn resume_prior_work_note_names_the_commit_and_warns() {
        assert_eq!(resume_prior_work_note(&[]), "");
        let one = resume_prior_work_note(&[("".into(), pw(1, "abc1234", "WIP(run-1) unfinished: S1", true), "feature/f".into())]);
        assert!(one.contains("stopped before it finished"), "{one}");
        assert!(one.contains("commit abc1234 (WIP(run-1) unfinished: S1)"), "{one}");
        assert!(one.contains("`git diff feature/f..HEAD`") && one.contains("`git log`"), "{one}");
        assert!(one.contains("do not start over blindly") && one.contains("not assume"), "{one}");
        let earlier = resume_prior_work_note(&[("".into(), pw(2, "abc1234", "WIP(run-2): S1", false), "feature/f".into())]);
        assert!(!earlier.contains("stopped before it finished"), "{earlier}");
        assert!(
            earlier.contains("An earlier run of this story already did work on this branch (2 commits, newest abc1234 WIP(run-2): S1), but the story is not finished: it is back at Ready."),
            "{earlier}"
        );
        assert!(earlier.contains("`git diff feature/f..HEAD`") && earlier.contains("`git log`"), "{earlier}");
        assert!(earlier.contains("do not start over blindly") && earlier.contains("not assume"), "{earlier}");
        let two = resume_prior_work_note(&[
            ("api".into(), pw(1, "a1", "s", true), "".into()),
            ("ui".into(), pw(3, "b2", "t", false), "".into()),
        ]);
        assert!(two.contains("in api") && two.contains("in ui") && two.contains("`git show b2`"), "{two}");
        assert!(two.contains("back at Ready") && two.contains("3 commits, newest b2"), "{two}");
        let one = resume_prior_work_note(&[(String::new(), pw(1, "c1", "WIP(run-1): S1", false), "base".into())]);
        assert!(one.contains("(1 commit, newest c1") && !one.contains("1 commits"), "{one}");
    }

    #[test]
    fn restart_note_is_the_continuation_text() {
        assert_eq!(
            restart_note(&W::Timeout),
            "A previous attempt at this step stopped: timed out. Its work is still in this worktree: commits on the branch plus any uncommitted changes. Check `git status` and `git log` first, then continue from where it stopped. Do not start over."
        );
    }

    #[test]
    fn waits_and_rate_limit_switches_spend_no_budget() {
        let ka = KeepAlive::default();
        let rl = W::RateLimited { resets_at: None };
        let mut s = st(1, 0);
        let r = recover(&rl, &s, false, 0, &ka);
        assert!(matches!(r, Recovery::WaitUntil { .. }));
        charge(&mut s, &r, &rl);
        assert_eq!(s, st(1, 0));
        let r = recover(&rl, &s, true, 0, &ka);
        assert!(matches!(r, Recovery::SwitchEngine { .. }));
        charge(&mut s, &r, &rl);
        assert_eq!(s, st(1, 0));
        let auth = W::AuthFailure { detail: "x".into() };
        let r = recover(&auth, &s, true, 0, &ka);
        charge(&mut s, &r, &auth);
        assert_eq!(s, st(1, 0));
        // Budgeted recoveries do spend.
        let stall = W::Stalled { silent_secs: 60 };
        let r = recover(&stall, &s, false, 0, &ka);
        charge(&mut s, &r, &stall);
        assert_eq!(s, st(2, 0));
        let r = recover(&stall, &s, true, 0, &ka);
        assert!(matches!(r, Recovery::SwitchEngine { .. }));
        charge(&mut s, &r, &stall);
        assert_eq!(s, st(2, 1));
    }

    #[test]
    fn default_edit_stall_exceeds_checks_timeout() {
        assert!(KeepAlive::default().stall_mins_edit > Checks::default().timeout_mins);
    }

    #[test]
    fn keepalive_section_parses_with_defaults_and_overrides() {
        let cfg: ProjectConfig = toml::from_str("name = \"x\"\n[keepalive]\nmax_restarts = 5\n").unwrap();
        assert_eq!(cfg.keepalive.max_restarts, 5);
        assert_eq!(cfg.keepalive, KeepAlive { max_restarts: 5, ..KeepAlive::default() });
        let d: ProjectConfig = toml::from_str("name = \"x\"\n").unwrap();
        assert_eq!(d.keepalive, KeepAlive::default());
        // Round-trips (scalars precede tables).
        let s = toml::to_string_pretty(&ProjectConfig::default()).unwrap();
        assert!(s.contains("[keepalive]"));
    }

    fn rl(util: f64, resets_at: Option<u64>) -> RateLimitInfo {
        RateLimitInfo { status: "allowed".into(), resets_at, window: None, utilization: util, usage_resets_at: resets_at }
    }

    #[test]
    fn pacing_follows_the_most_used_window_and_its_reset() {
        // C5: seven_day is nearly exhausted while five_hour (the top-level
        // window) resets sooner: pacing must hold until seven_day's reset (B),
        // while a rejection's wait keeps the top-level reset (A).
        let (a, b) = (1_000_000u64, 1_500_000u64);
        let line = format!(
            r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"allowed_warning","resetsAt":{a},"rateLimitType":"five_hour","unifiedWindows":{{"five_hour":{{"utilization":0.09,"resetsAt":{a}}},"seven_day":{{"utilization":0.97,"resetsAt":{b}}}}}}}}}"#
        );
        let mut s = crate::outcome::StreamSignals::default();
        s.observe_claude(&line);
        let info = s.rate_limit.clone().unwrap();
        assert_eq!(info.resets_at, Some(a), "the status's own reset (the rejection wait) is unchanged");
        assert_eq!(info.window.as_deref(), Some("seven_day"));
        assert!((info.utilization - 0.97).abs() < 1e-9);
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        f.observe_rate_limit("claude", &info, a - 100);
        assert_eq!(f.live_usage("claude", a + 10, &ka), Some((0.97, b)), "still paced after five_hour resets");
        assert_eq!(f.parallel_cap("claude", 3, a + 10, &ka), 0);
        assert_eq!(f.usable_at("claude", a + 10, &ka), Some(b));
        assert_eq!(f.live_usage("claude", b, &ka), None, "expires at seven_day's reset");
        assert_eq!(f.parallel_cap("claude", 3, b, &ka), 3);
    }

    #[test]
    fn pacing_reset_falls_back_to_the_top_level_reset() {
        // The most-used window has no resetsAt, or there are no windows: the
        // top-level resetsAt and rateLimitType are used.
        let mut s = crate::outcome::StreamSignals::default();
        s.observe_claude(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":500,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.1,"resetsAt":400},"seven_day":{"utilization":0.9}}}}"#);
        let info = s.rate_limit.clone().unwrap();
        assert_eq!((info.resets_at, info.window.as_deref()), (Some(500), Some("five_hour")));
        assert!((info.utilization - 0.9).abs() < 1e-9);
        let mut f = Fleet::default();
        f.observe_rate_limit("claude", &info, 100);
        assert_eq!(f.live_usage("claude", 499, &KeepAlive::default()), Some((0.9, 500)));
        let mut s = crate::outcome::StreamSignals::default();
        s.observe_claude(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":700,"rateLimitType":"seven_day"}}"#);
        let info = s.rate_limit.clone().unwrap();
        assert_eq!((info.resets_at, info.window.as_deref(), info.utilization), (Some(700), Some("seven_day"), 0.0));
        let mut f = Fleet::default();
        f.observe_rate_limit("claude", &info, 100);
        assert_eq!(f.live_usage("claude", 699, &KeepAlive::default()), Some((0.0, 700)));
    }

    #[test]
    fn three_crashes_in_ten_minutes_pause_only_that_engine() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        let c = W::Crashed { detail: "x".into() };
        assert!(f.record("claude", &c, 1000, &ka).is_none());
        assert!(f.record("claude", &W::Timeout, 1100, &ka).is_none());
        assert!(f.record("claude", &W::Stalled { silent_secs: 5 }, 1200, &ka).is_some());
        assert!(!f.available("claude", 1300));
        assert!(f.available("codex", 1300));
        assert_eq!(f.parallel_cap("claude", 3, 1300, &ka), 0);
        assert!(f.available("claude", 1200 + 15 * 60));
        // window was cleared: one more failure does not re-trip
        assert!(f.record("claude", &c, 3000, &ka).is_none());
    }

    #[test]
    fn failures_outside_the_window_do_not_trip() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        for t in [0, 400, 800, 1200, 1600] {
            assert!(f.record("claude", &W::Timeout, t, &ka).is_none());
        }
        assert!(f.available("claude", 1700));
    }

    #[test]
    fn rate_limit_pauses_until_reset_then_resumes() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert!(f.record("claude", &W::RateLimited { resets_at: Some(5000) }, 1000, &ka).is_some());
        assert!(!f.available("claude", 5059));
        assert!(f.available("claude", 5060));
        assert!(f.record("codex", &W::RateLimited { resets_at: None }, 1000, &ka).is_some());
        assert!(!f.available("codex", 1000 + 15 * 60 - 1));
        assert!(f.available("codex", 1000 + 15 * 60));
        assert!(f.record("claude", &W::Completed, 6000, &ka).is_none());
    }

    #[test]
    fn auth_failure_pauses_until_marked_ok() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert!(f.record("claude", &W::AuthFailure { detail: "x".into() }, 0, &ka).is_some());
        assert!(!f.available("claude", u64::MAX / 2));
        f.mark_auth_ok("claude");
        assert!(f.available("claude", 1));
    }

    #[test]
    fn pacing_names_the_state_and_when_it_ends() {
        let ka = KeepAlive::default();
        const NOW: u64 = 1_000;
        let at = |util: f64| {
            let mut f = Fleet::default();
            f.observe_rate_limit("claude", &rl(util, Some(NOW + 300)), NOW);
            f
        };
        assert_eq!(at(0.50).pacing("claude", NOW, &ka), Pacing::Normal);
        assert_eq!(at(0.80).pacing("claude", NOW, &ka), Pacing::Slowed { utilization: 0.80, until: NOW + 300 });
        assert_eq!(at(0.95).pacing("claude", NOW, &ka), Pacing::Stopped { utilization: 0.95, until: NOW + 300 });
        assert_eq!(at(0.99).pacing("claude", NOW + 300, &ka), Pacing::Normal, "the reset ends it");
        assert_eq!(at(0.99).pacing("codex", NOW, &ka), Pacing::Normal, "no reading for that engine");
        let mut f = Fleet::default();
        f.record("claude", &W::RateLimited { resets_at: Some(NOW + 600) }, NOW, &ka);
        assert_eq!(f.pacing("claude", NOW + 1, &ka), Pacing::Normal, "a breaker pause alone is not pacing");
    }

    #[test]
    fn pacing_slows_then_stops_then_recovers_after_reset() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert_eq!(f.parallel_cap("claude", 3, 100, &ka), 3);
        f.observe_rate_limit("claude", &rl(0.85, Some(5000)), 100);
        assert_eq!(f.parallel_cap("claude", 3, 200, &ka), 1);
        f.observe_rate_limit("claude", &rl(0.97, Some(5000)), 300);
        assert_eq!(f.parallel_cap("claude", 3, 400, &ka), 0);
        assert_eq!(f.live_usage("claude", 400, &ka).map(|(u, _)| u), Some(0.97));
        assert_eq!(f.parallel_cap("claude", 3, 5000, &ka), 3);
        assert_eq!(f.live_usage("claude", 5000, &ka), None);
    }

    #[test]
    fn pacing_without_reset_time_expires_after_backoff() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        f.observe_rate_limit("claude", &rl(0.99, None), 1000);
        assert_eq!(f.parallel_cap("claude", 3, 1000 + 15 * 60 - 1, &ka), 0);
        assert_eq!(f.parallel_cap("claude", 3, 1000 + 15 * 60, &ka), 3);
    }

    #[test]
    fn auth_pause_survives_later_pauses() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert!(f.record("claude", &W::AuthFailure { detail: "x".into() }, 0, &ka).is_some());
        for t in [10, 20, 25] {
            assert!(f.record("claude", &W::Timeout, t, &ka).is_none()); // third trips; auth outlasts
        }
        assert!(f.record("claude", &W::RateLimited { resets_at: Some(100) }, 30, &ka).is_none());
        assert!(!f.available("claude", 1_000_000));
        f.mark_auth_ok("claude");
        assert!(f.available("claude", 1_000_000));
    }

    #[test]
    fn auth_pause_is_not_replaced_by_breaker_trip() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        f.record("claude", &W::AuthFailure { detail: "x".into() }, 0, &ka);
        assert!(f.record("claude", &W::Timeout, 1, &ka).is_none());
        assert!(f.record("claude", &W::Timeout, 2, &ka).is_none());
        assert!(f.record("claude", &W::Timeout, 3, &ka).is_none()); // trips; auth outlasts
        assert!(!f.available("claude", 3 + 15 * 60 + 1));
    }

    #[test]
    fn breaker_pause_is_not_shortened_but_can_be_extended() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        for t in [0, 1] { f.record("claude", &W::Timeout, t, &ka); }
        assert!(f.record("claude", &W::Timeout, 2, &ka).is_some()); // until 902
        assert!(f.record("claude", &W::RateLimited { resets_at: Some(122) }, 3, &ka).is_none());
        assert!(!f.available("claude", 901));
        assert!(f.record("claude", &W::RateLimited { resets_at: Some(2000) }, 4, &ka).is_some());
        assert!(!f.available("claude", 2059));
        assert!(f.available("claude", 2060));
    }

    #[test]
    fn usable_at_is_the_later_of_pause_end_and_pacing_reset() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert_eq!(f.usable_at("claude", 100, &ka), Some(100), "a healthy engine is usable now");
        f.record("claude", &W::RateLimited { resets_at: Some(5000) }, 100, &ka);
        assert_eq!(f.usable_at("claude", 200, &ka), Some(5060));
        // Pacing stopped it until a later reset: both must clear.
        f.observe_rate_limit("claude", &rl(0.97, Some(7000)), 200);
        assert_eq!(f.usable_at("claude", 300, &ka), Some(7000));
        assert_eq!(f.usable_at("claude", 7000, &ka), Some(7000), "usable once both passed");
        // Slowed (not stopped) pacing does not hold it back.
        f.observe_rate_limit("codex", &rl(0.85, Some(9000)), 200);
        assert_eq!(f.usable_at("codex", 300, &ka), Some(300));
        // An auth pause has no known end.
        f.record("agy", &W::AuthFailure { detail: "x".into() }, 0, &ka);
        assert_eq!(f.usable_at("agy", 300, &ka), None);
        f.mark_auth_ok("agy");
        assert_eq!(f.usable_at("agy", 300, &ka), Some(300));
    }

    fn offline() -> WorkerOutcome { W::Offline { detail: "API unreachable after 10 retries".into() } }

    #[test]
    fn offline_waits_without_consuming_restarts_and_backs_off() {
        let ka = KeepAlive::default();
        let now = 1_000_000;
        let mut s = RetryState::default();
        // Waits of 2, 5 and 10 minutes, whether or not another engine is up:
        // network loss is machine-wide, so Offline never switches engine.
        for (i, mins) in [2u64, 5, 10].into_iter().enumerate() {
            let r = recover(&offline(), &s, i % 2 == 0, now, &ka);
            match &r {
                Recovery::WaitUntil { until, reason } => {
                    assert_eq!(*until, now + mins * 60, "wait {}", i + 1);
                    assert_eq!(reason, "offline: API unreachable after 10 retries");
                }
                o => panic!("wait {}: {o:?}", i + 1),
            }
            charge(&mut s, &r, &offline());
        }
        assert_eq!((s.restarts, s.switches, s.offline_waits), (0, 0, 3));
        // The fourth and every later wait is the 15-minute cap; never a park.
        for _ in 0..20 {
            let r = recover(&offline(), &s, false, now, &ka);
            assert_eq!(r, Recovery::WaitUntil { until: now + 15 * 60, reason: offline().label() });
            charge(&mut s, &r, &offline());
        }
        assert_eq!((s.restarts, s.switches), (0, 0), "an outage spends no restart");
        // Even a step whose restarts and switches are spent waits, never parks.
        let spent = RetryState { restarts: 2, switches: 1, login_rechecked: true, offline_waits: 0 };
        assert!(matches!(recover(&offline(), &spent, true, now, &ka), Recovery::WaitUntil { .. }));
        // Another outcome resets the escalation.
        let crash = W::Crashed { detail: "boom".into() };
        let r = recover(&crash, &s, false, now, &ka);
        charge(&mut s, &r, &crash);
        assert_eq!((s.restarts, s.offline_waits), (1, 0));
        match recover(&offline(), &s, false, now, &ka) {
            Recovery::WaitUntil { until, .. } => assert_eq!(until, now + 2 * 60),
            o => panic!("{o:?}"),
        }
        // A configured cap below the schedule holds every wait at the cap.
        let short = KeepAlive { offline_backoff_max_mins: 4, ..KeepAlive::default() };
        let far = RetryState { offline_waits: 7, ..Default::default() };
        assert_eq!(recover(&offline(), &far, false, now, &short), Recovery::WaitUntil { until: now + 4 * 60, reason: offline().label() });
        // A zero cap still waits a minute rather than spinning.
        let zero = KeepAlive { offline_backoff_max_mins: 0, ..KeepAlive::default() };
        assert_eq!(recover(&offline(), &far, false, now, &zero), Recovery::WaitUntil { until: now + 60, reason: offline().label() });
    }

    #[test]
    fn offline_backoff_section_parses() {
        let cfg: ProjectConfig = toml::from_str("name = \"x\"\n[keepalive]\noffline_backoff_max_mins = 30\n").unwrap();
        assert_eq!(cfg.keepalive.offline_backoff_max_mins, 30);
        assert_eq!(KeepAlive::default().offline_backoff_max_mins, 15);
    }

    #[test]
    fn offline_pauses_the_engine_but_not_the_breaker() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert_eq!(f.record("claude", &offline(), 1000, &ka), Some("offline: API unreachable after 10 retries".into()));
        assert!(!f.available("claude", 1000 + 5 * 60 - 1));
        assert!(f.available("claude", 1000 + 5 * 60));
        assert!(f.available("codex", 1001), "only that engine is paused");
        // Repeated outages extend the pause, and never count as crashes.
        for t in [1100, 1200, 1300] {
            assert!(f.record("claude", &offline(), t, &ka).is_some(), "extended at {t}");
        }
        assert_eq!(f.usable_at("claude", 1400, &ka), Some(1300 + 5 * 60));
        let c = W::Crashed { detail: "x".into() };
        assert!(f.record("claude", &c, 2000, &ka).is_none());
        assert!(f.record("claude", &c, 2001, &ka).is_none(), "two crashes after four outages do not trip");
        assert!(f.record("claude", &c, 2002, &ka).is_some(), "the third crash trips as before");
        // An offline pause never shortens a longer one, nor replaces an auth pause.
        let mut g = Fleet::default();
        g.record("claude", &W::RateLimited { resets_at: Some(10_000) }, 0, &ka);
        assert!(g.record("claude", &offline(), 100, &ka).is_none());
        assert!(!g.available("claude", 9_000));
        g.record("codex", &W::AuthFailure { detail: "x".into() }, 0, &ka);
        assert!(g.record("codex", &offline(), 100, &ka).is_none());
        assert!(!g.available("codex", 1_000_000));
    }

    #[test]
    fn the_offline_streak_runs_from_the_first_outage_until_any_other_outcome() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        assert_eq!(f.offline(), None);
        f.record("claude", &offline(), 1000, &ka);
        let api = W::Offline { detail: "API error 503".into() };
        f.record("claude", &api, 1500, &ka);
        // Outlasts its 5-minute pause: the streak is about the network.
        assert_eq!(f.offline(), Some(OfflineSince { since: 1000, reason: "offline: API error 503".into() }));
        f.record("codex", &offline(), 900, &ka);
        assert_eq!(f.offline().map(|o| o.since), Some(900), "the earliest engine's streak");
        // A cancel says nothing about the network; another failure ends
        // only that engine's streak (its API was reached).
        f.record("codex", &W::Cancelled, 950, &ka);
        assert_eq!(f.offline().map(|o| o.since), Some(900));
        f.record("codex", &W::Crashed { detail: "x".into() }, 960, &ka);
        assert_eq!(f.offline().map(|o| o.since), Some(1000));
        f.record("claude", &W::RateLimited { resets_at: None }, 2000, &ka);
        assert_eq!(f.offline(), None, "a rate limit reached the API");
    }

    #[test]
    fn a_completed_run_on_any_engine_ends_every_offline_streak() {
        // Network loss is machine-wide: once any engine completes a run, the
        // 10:00 outage is over and an 18:00 halt must not report it.
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        f.record("claude", &offline(), 36_000, &ka);
        f.record("codex", &offline(), 36_100, &ka);
        assert_eq!(f.offline().map(|o| o.since), Some(36_000));
        f.record("codex", &W::Completed, 40_000, &ka);
        assert_eq!(f.offline(), None, "claude's streak ended too");
        // A later outage starts a new streak, from its own time.
        f.record("claude", &offline(), 64_000, &ka);
        assert_eq!(f.offline().map(|o| o.since), Some(64_000));
    }

    #[test]
    fn mark_auth_ok_leaves_timed_pauses_intact() {
        let ka = KeepAlive::default();
        let mut f = Fleet::default();
        f.record("claude", &W::RateLimited { resets_at: Some(5000) }, 0, &ka);
        f.mark_auth_ok("claude");
        assert!(!f.available("claude", 100));
        for t in [0, 1, 2] { f.record("codex", &W::Timeout, t, &ka); }
        f.mark_auth_ok("codex");
        assert!(!f.available("codex", 100));
    }
}
