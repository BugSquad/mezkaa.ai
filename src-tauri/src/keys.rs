//! Project keys and ticket ids: the pure rules. A project's key is four ASCII
//! letters or digits taken from its name (`TIDE`); a ticket or roadmap feature
//! is `<KEY>-<n>`, a split phase `<KEY>-<n>-P<k>`. This module only reads and
//! forms text; the stored key and the counter live in `db.rs`.

use std::cmp::Ordering;

/// The key for a project name: its ASCII letters and digits, upper-cased, the
/// first four; `PROJ` when there are none.
pub fn project_key(name: &str) -> String {
    let k: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(4)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if k.is_empty() { "PROJ".to_string() } else { k }
}

/// The number of `<KEY>-<digits>` (case ignored) or, for the old form,
/// `STORY-<digits>`. `None` for a split phase or anything else.
pub fn number_of(id: &str, key: &str) -> Option<u32> {
    let (prefix, digits) = id.split_once('-')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if prefix.eq_ignore_ascii_case(key) || prefix.eq_ignore_ascii_case("STORY") {
        digits.parse().ok()
    } else {
        None
    }
}

/// `<KEY>-<n>`, the number unpadded.
pub fn format_id(key: &str, n: u32) -> String {
    format!("{key}-{n}")
}

/// Orders ids by prefix, then number numerically, then the rest (`-P<k>`
/// after its parent). Text that is not an id sorts by plain string order.
pub fn cmp_ids(a: &str, b: &str) -> Ordering {
    fn split(id: &str) -> Option<(&str, u32, &str)> {
        let (prefix, tail) = id.split_once('-')?;
        let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
        if end == 0 {
            return None;
        }
        let n = tail[..end].parse().ok()?;
        Some((prefix, n, &tail[end..]))
    }
    fn phase(tail: &str) -> Option<u32> {
        tail.strip_prefix("-P")?.parse().ok()
    }
    match (split(a), split(b)) {
        (Some((pa, na, ra)), Some((pb, nb, rb))) => {
            pa.to_ascii_lowercase()
                .cmp(&pb.to_ascii_lowercase())
                .then(na.cmp(&nb))
                .then_with(|| match (phase(ra), phase(rb)) {
                    (Some(x), Some(y)) => x.cmp(&y).then_with(|| ra.cmp(rb)),
                    _ => ra.cmp(rb),
                })
        }
        _ => a.cmp(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_from_plain_name() {
        assert_eq!(project_key("Tidepool"), "TIDE");
    }

    #[test]
    fn key_short_name() {
        assert_eq!(project_key("Ab"), "AB");
    }

    #[test]
    fn key_skips_symbols() {
        assert_eq!(project_key("my app!"), "MYAP");
        assert_eq!(project_key("3d-kit"), "3DKI");
    }

    #[test]
    fn key_none_is_proj() {
        assert_eq!(project_key("منارة"), "PROJ");
    }

    #[test]
    fn number_of_key_and_legacy() {
        assert_eq!(number_of("TIDE-12", "TIDE"), Some(12));
        assert_eq!(number_of("tide-12", "TIDE"), Some(12));
        assert_eq!(number_of("STORY-007", "TIDE"), Some(7));
        assert_eq!(number_of("TIDE-12-P1", "TIDE"), None);
        assert_eq!(number_of("X-3", "TIDE"), None);
        assert_eq!(number_of("TIDE-", "TIDE"), None);
    }

    #[test]
    fn cmp_ids_numeric() {
        assert_eq!(cmp_ids("TIDE-2", "TIDE-10"), Ordering::Less);
        assert_eq!(cmp_ids("TIDE-2", "TIDE-2-P1"), Ordering::Less);
        assert_eq!(cmp_ids("TIDE-2-P1", "TIDE-3"), Ordering::Less);
    }

    #[test]
    fn cmp_ids_prefix_case_and_phase_numbers() {
        assert_eq!(cmp_ids("TIDE-2-P2", "TIDE-2-P10"), Ordering::Less);
        assert_eq!(cmp_ids("TIDE-2-P10", "TIDE-2-P2"), Ordering::Greater);
        assert_eq!(cmp_ids("tide-2", "TIDE-2"), Ordering::Equal);
        assert_eq!(cmp_ids("tide-2", "TIDE-10"), Ordering::Less);
        assert_eq!(cmp_ids("Tide-3", "TIDE-2"), Ordering::Greater);
    }

    #[test]
    fn format_id_is_unpadded() {
        assert_eq!(format_id("TIDE", 7), "TIDE-7");
    }
}
