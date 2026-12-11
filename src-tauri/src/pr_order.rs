//! The merge order of a PR description: which other open Mezkaa PRs this one
//! must merge after, read from which tickets each feature branch carries.
//! Pure but for `tickets_carried`, which reads local refs through `git::run_git`.

use std::collections::BTreeSet;
use std::path::Path;

/// One PR as the order sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    pub number: u64,
    pub slug: String,
    /// The record's finished tickets (`PrTicket.parked == None`).
    pub own: Vec<String>,
    /// The keys whose merge subject the branch has beyond `origin/<default>`.
    pub carries: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MergeOrder {
    pub after: Vec<u64>,
    pub carried: Vec<(u64, Vec<String>)>,
    pub cycles: Vec<u64>,
    /// This PR's own number, which a cycle line names beside the other's.
    pub this: u64,
}

fn meets(own: &[String], carries: &BTreeSet<String>) -> bool {
    own.iter().any(|k| carries.contains(k))
}

pub fn merge_order(this: &Side, this_base_slug: Option<&str>, others: &[Side]) -> MergeOrder {
    let mut sorted: Vec<&Side> = others.iter().filter(|o| o.number != this.number).collect();
    sorted.sort_by_key(|o| o.number);
    let mut out = MergeOrder { this: this.number, ..MergeOrder::default() };
    for o in sorted {
        if !meets(&o.own, &this.carries) {
            continue;
        }
        out.after.push(o.number);
        if this_base_slug != Some(o.slug.as_str()) {
            let keys: Vec<String> = o.own.iter().filter(|k| this.carries.contains(*k)).cloned().collect();
            out.carried.push((o.number, keys));
        }
        if meets(&this.own, &o.carries) {
            out.cycles.push(o.number);
        }
    }
    out
}

/// The order's text when this PR's own branch cannot be read (ruling R13): never
/// "Independent", which would be a guess.
pub const UNREAD: &str = "Mezkaa could not read the branches to work out a merge order.";

/// "a", "a and b", "a, b and c".
fn list(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        n => format!("{} and {}", items[..n - 1].join(", "), items[n - 1]),
    }
}

pub fn order_text(o: &MergeOrder) -> String {
    let mut lines = Vec::new();
    if o.after.is_empty() {
        lines.push("Independent: can merge on its own.".to_string());
    } else {
        let nums: Vec<String> = o.after.iter().map(|n| format!("#{n}")).collect();
        lines.push(format!("Merge after {}.", list(&nums)));
    }
    for (n, keys) in &o.carried {
        let keys: Vec<String> = keys.iter().map(|k| crate::delivery::inert(k)).collect();
        lines.push(format!("Also carries {} from #{n}.", list(&keys)));
    }
    if !o.cycles.is_empty() {
        let mut all: Vec<u64> = o.cycles.clone();
        all.push(o.this);
        all.sort_unstable();
        all.dedup();
        let nums: Vec<String> = all.iter().map(|n| format!("#{n}")).collect();
        lines.push(format!("{} contain each other's work: merge them back to back.", list(&nums)));
    }
    lines.join("\n")
}

/// The ticket key of a ticket-merge subject `merge <KEY>: <title>`.
pub fn ticket_key(subject: &str) -> Option<String> {
    let rest = subject.strip_prefix("merge ")?;
    let key = &rest[..rest.find(": ")?];
    let ok = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then(|| key.to_string())
}

pub fn tickets_carried(root: &Path, branch: &str, default_ref: &str) -> Result<BTreeSet<String>, String> {
    let args = ["log", branch, &format!("^{default_ref}"), "--format=%s"].map(String::from);
    let out = crate::git::run_git(root, &args)?;
    Ok(out.lines().filter_map(ticket_key).collect())
}

/// The digits after `/pull/`.
pub fn pr_number(url: &str) -> Option<u64> {
    let rest = &url[url.find("/pull/")? + "/pull/".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(n: u64, own: &[&str], carries: &[&str]) -> Side {
        Side {
            number: n,
            slug: format!("s{n}"),
            own: own.iter().map(|s| s.to_string()).collect(),
            carries: carries.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn ticket_key_reads_only_ticket_merges() {
        assert_eq!(ticket_key("merge TIDE-73: Index overlapping finding locations"), Some("TIDE-73".into()));
        assert_eq!(ticket_key("merge TIDE-58-P1: Distinguish x (phase 1/2)"), Some("TIDE-58-P1".into()));
        assert_eq!(ticket_key("merge feature/a into feature/b"), None);
        assert_eq!(ticket_key("WIP(run-10): TIDE-73"), None);
    }

    #[test]
    fn independent() {
        let o = merge_order(&side(5, &["A-1"], &[]), None, &[side(6, &["A-2"], &[])]);
        assert_eq!(order_text(&o), "Independent: can merge on its own.");
    }

    #[test]
    fn after_one_and_after_three() {
        let this = side(20, &[], &["A-1", "A-2", "A-3"]);
        let base = Some("s9");
        let one = merge_order(&this, base, &[side(9, &["A-1"], &[])]);
        assert_eq!(order_text(&one), "Merge after #9.");
        let three = merge_order(
            &this,
            None,
            &[side(13, &["A-3"], &[]), side(9, &["A-1"], &[]), side(12, &["A-2"], &[])],
        );
        assert_eq!(three.after, vec![9, 12, 13]);
        assert!(order_text(&three).starts_with("Merge after #9, #12 and #13.\n"));
        let three = MergeOrder { carried: vec![], ..three };
        assert_eq!(order_text(&three), "Merge after #9, #12 and #13.");
    }

    #[test]
    fn carries_names_hidden_tickets_but_not_the_base() {
        let this = side(20, &[], &["TIDE-73", "TIDE-1"]);
        let o = merge_order(&this, Some("s9"), &[side(9, &["TIDE-1"], &[]), side(16, &["TIDE-73"], &[])]);
        assert_eq!(order_text(&o), "Merge after #9 and #16.\nAlso carries TIDE-73 from #16.");
    }

    #[test]
    fn cycle_is_named() {
        let this = side(13, &["A-1"], &["B-1"]);
        let o = merge_order(&this, Some("s16"), &[side(16, &["B-1"], &["A-1"])]);
        assert_eq!(o.cycles, vec![16]);
        assert_eq!(
            order_text(&o),
            "Merge after #16.\n#13 and #16 contain each other's work: merge them back to back."
        );
    }

    #[test]
    fn a_tangle_is_one_line_ascending() {
        let this = side(12, &["A-1"], &["B-1", "C-1"]);
        let o = merge_order(&this, None, &[side(13, &["B-1"], &["A-1"]), side(10, &["C-1"], &["A-1"])]);
        assert_eq!(o.cycles, vec![10, 13]);
        assert_eq!(
            order_text(&o),
            "Merge after #10 and #13.\nAlso carries C-1 from #10.\nAlso carries B-1 from #13.\n#10, #12 and #13 contain each other's work: merge them back to back."
        );
    }

    #[test]
    fn merged_parent_drops_out() {
        let this = side(20, &[], &["A-2"]);
        let o = merge_order(&this, None, &[side(9, &["A-1"], &[]), side(12, &["A-2"], &[])]);
        assert_eq!(o.after, vec![12]);
    }

    fn g(d: &Path, args: &[&str]) -> String {
        crate::git::run_git(d, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn tickets_carried_reads_a_real_repo() {
        let d = std::env::temp_dir().join(format!("mezkaa_pr_order_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        g(&d, &["init", "-q", "-b", "main"]);
        g(&d, &["config", "user.email", "t@t.dev"]);
        g(&d, &["config", "user.name", "Test"]);
        g(&d, &["commit", "-q", "--allow-empty", "-m", "seed"]);
        g(&d, &["update-ref", "refs/remotes/origin/main", "main"]);
        g(&d, &["checkout", "-q", "-b", "feature/f"]);
        for m in ["merge A-1: x", "WIP(run-1): A-1", "merge feature/f into feature/g", "merge A-2: y"] {
            g(&d, &["commit", "-q", "--allow-empty", "-m", m]);
        }
        let want = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<BTreeSet<String>>();
        assert_eq!(tickets_carried(&d, "feature/f", "origin/main"), Ok(want(&["A-1", "A-2"])));
        let a1 = g(&d, &["log", "--format=%H", "--grep=^merge A-1:"]);
        g(&d, &["update-ref", "refs/remotes/origin/main", &a1]);
        assert_eq!(tickets_carried(&d, "feature/f", "origin/main"), Ok(want(&["A-2"])));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pr_number_parses_pull_urls() {
        assert_eq!(pr_number("https://github.com/o/r/pull/42"), Some(42));
        assert_eq!(pr_number("https://github.com/o/r/pull/7/files"), Some(7));
        assert_eq!(pr_number("https://github.com/o/r"), None);
        assert_eq!(pr_number("https://github.com/o/r/pull/x"), None);
    }
}
