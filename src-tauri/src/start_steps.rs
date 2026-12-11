//! The steps Start goes through while it prepares (sign-in, GitHub access,
//! base checks, planning): pure bookkeeping of which step runs since when, and
//! the one Log line that sums them up. No I/O, no clock: callers pass `now`.

/// One preparation step of Start. `since` is unix seconds.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct StartStep {
    pub label: String,
    pub detail: Option<String>,
    pub since: u64,
}

pub const SIGN_IN: &str = "checking engine sign-in";
pub const ACCESS: &str = "checking GitHub access and tools";
pub const BASE_CHECKS: &str = "running the checks on the base";
pub const PLANNING: &str = "planning the run";

/// The step while Antigravity's safety check runs for a version with no outcome yet.
pub fn agy_fence(version: &str) -> String {
    format!("checking Antigravity {version}'s safety settings")
}

/// One ended step: its short name (as in `summary`), when it began (unix seconds), seconds spent.
#[derive(Clone, Debug, PartialEq)]
pub struct StepDone {
    pub name: String,
    pub since: u64,
    pub secs: u64,
}

#[derive(Default)]
pub struct StartSteps {
    current: Option<StartStep>,
    /// Ended steps: label, when it began, seconds spent.
    done: Vec<(String, u64, u64)>,
    first_since: Option<u64>,
    last_end: u64,
}

impl StartSteps {
    /// Ends the current step at `now` and begins `label`.
    pub fn begin(&mut self, label: &str, detail: Option<&str>, now: u64) -> StartStep {
        self.finish(now);
        let step = StartStep { label: label.to_string(), detail: detail.map(str::to_string), since: now };
        self.first_since.get_or_insert(now);
        self.current = Some(step.clone());
        step
    }

    /// Replaces the current step's detail; `None` when no step is running.
    pub fn detail(&mut self, detail: &str) -> Option<StartStep> {
        let cur = self.current.as_mut()?;
        cur.detail = Some(detail.to_string());
        Some(cur.clone())
    }

    /// Ends the current step at `now`.
    pub fn finish(&mut self, now: u64) {
        if let Some(cur) = self.current.take() {
            self.done.push((cur.label, cur.since, now.saturating_sub(cur.since)));
            self.last_end = self.last_end.max(now);
        }
    }

    /// The ended steps, in order.
    pub fn steps(&self) -> Vec<StepDone> {
        self.done
            .iter()
            .map(|(label, since, secs)| StepDone { name: short_name(label).to_string(), since: *since, secs: *secs })
            .collect()
    }

    /// The Log line, or `None` when no step ran.
    pub fn summary(&self) -> Option<String> {
        let first = self.first_since?;
        if self.done.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .done
            .iter()
            .map(|(label, _, secs)| format!("{} {}", short_name(label), duration_text(*secs)))
            .collect();
        Some(format!(
            "Start took {}: {}",
            duration_text(self.last_end.saturating_sub(first)),
            parts.join(" · ")
        ))
    }
}

fn short_name(label: &str) -> &str {
    match label {
        SIGN_IN => "engine sign-in",
        ACCESS => "GitHub and tools",
        BASE_CHECKS => "checks on the base",
        PLANNING => "planning",
        other => other,
    }
}

/// "45 s", "1 min 24 s", "2 min 0 s".
pub fn duration_text(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{} min {} s", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_timed_and_summed_into_one_line() {
        let mut s = StartSteps::default();
        assert_eq!(s.summary(), None);
        assert_eq!(s.detail("x"), None);
        let a = s.begin(SIGN_IN, Some("claude, codex"), 100);
        assert_eq!(a, StartStep { label: SIGN_IN.into(), detail: Some("claude, codex".into()), since: 100 });
        s.begin(ACCESS, None, 106);
        let c = s.begin(BASE_CHECKS, None, 115);
        assert_eq!(c.detail, None);
        let d = s.detail("tidepool: swift test").unwrap();
        assert_eq!((d.label.as_str(), d.detail.as_deref(), d.since), (BASE_CHECKS, Some("tidepool: swift test"), 115));
        s.begin(PLANNING, Some("codex"), 167);
        s.finish(184);
        assert_eq!(
            s.summary().unwrap(),
            "Start took 1 min 24 s: engine sign-in 6 s · GitHub and tools 9 s · checks on the base 52 s · planning 17 s"
        );
    }

    #[test]
    fn the_agy_fence_step_names_the_version() {
        assert_eq!(agy_fence("1.5.27"), "checking Antigravity 1.5.27's safety settings");
    }

    #[test]
    fn a_quick_step_reads_as_zero_seconds_and_an_unknown_label_is_kept() {
        let mut s = StartSteps::default();
        s.begin(BASE_CHECKS, None, 10);
        s.begin("something else", None, 10);
        s.finish(13);
        assert_eq!(s.summary().unwrap(), "Start took 3 s: checks on the base 0 s · something else 3 s");
    }

    #[test]
    fn ended_steps_keep_their_begin_times() {
        let mut s = StartSteps::default();
        s.begin(SIGN_IN, None, 100);
        s.begin(ACCESS, None, 156);
        s.finish(161);
        assert_eq!(
            s.steps(),
            vec![
                StepDone { name: "engine sign-in".into(), since: 100, secs: 56 },
                StepDone { name: "GitHub and tools".into(), since: 156, secs: 5 },
            ]
        );
        assert_eq!(s.summary().unwrap(), "Start took 1 min 1 s: engine sign-in 56 s · GitHub and tools 5 s");
    }

    #[test]
    fn durations_read_in_seconds_and_minutes() {
        assert_eq!(duration_text(0), "0 s");
        assert_eq!(duration_text(45), "45 s");
        assert_eq!(duration_text(84), "1 min 24 s");
        assert_eq!(duration_text(120), "2 min 0 s");
    }

    #[test]
    fn a_clock_going_backwards_counts_as_zero() {
        let mut s = StartSteps::default();
        s.begin(PLANNING, None, 50);
        s.finish(40);
        assert_eq!(s.summary().unwrap(), "Start took 0 s: planning 0 s");
    }
}
