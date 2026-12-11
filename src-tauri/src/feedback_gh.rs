//! Feedback on a feature's PR, the `gh` side: the arguments of the one GraphQL
//! call that reads a PR's comments, reviews and line threads, the parser of its
//! answer into a `feedback::PrRead` (all or nothing: an answer it cannot read in
//! full is an error, never a partly filled read), and the arguments of the
//! `gh pr comment` call that posts a round's summary. The calls go through the
//! `delivery::Gh` trait handed in; nothing here builds one, decides anything
//! about points, or writes to a ticket. Callers pass only a link that
//! `delivery::is_project_pr_url` passed.

use crate::delivery::{one_line, pr_parts, with_body_file, Gh};
use crate::feedback::{GhComment, GhThread, PrRead};
use serde_json::Value;
use std::path::Path;

/// The query: one read of a PR's state, comments, reviews and line threads.
/// 100 is GitHub's most per page; the PR's owner, name and number are variables.
const QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
viewer { login } \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
state isDraft \
comments(last: 100) { pageInfo { hasPreviousPage } nodes { id author { login __typename } body createdAt url } } \
reviews(last: 100) { pageInfo { hasPreviousPage } nodes { id author { login __typename } body state submittedAt url } } \
reviewThreads(last: 100) { pageInfo { hasPreviousPage } nodes { id isResolved path line \
comments(first: 100) { pageInfo { hasNextPage } nodes { id author { login __typename } body createdAt url } } } } } } }";

/// `gh api graphql` with the query as one argument; `-F` sends `number` as an integer.
pub fn read_argv(owner: &str, name: &str, number: u64) -> Vec<String> {
    vec![
        "api".into(),
        "graphql".into(),
        // `-f` keeps owner and name raw strings: `-F` would turn `null` or digits into
        // other types and read a file for a value starting with `@`.
        "-f".into(),
        format!("owner={owner}"),
        "-f".into(),
        format!("name={name}"),
        "-F".into(),
        format!("number={number}"),
        "-f".into(),
        format!("query={QUERY}"),
    ]
}

/// Seconds-precision UTC `YYYY-MM-DDTHH:MM:SSZ` to epoch milliseconds; 0 when it does not parse.
fn parse_time(s: &str) -> u64 {
    fn n(s: &str, a: usize, b: usize) -> Option<i64> {
        let part = s.get(a..b)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    }
    let go = || -> Option<u64> {
        let b = s.as_bytes();
        if s.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
            return None;
        }
        let (y, m, d, hh, mm, ss) = (n(s, 0, 4)?, n(s, 5, 7)?, n(s, 8, 10)?, n(s, 11, 13)?, n(s, 14, 16)?, n(s, 17, 19)?);
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
            return None;
        }
        // Days since 1970-01-01 (civil-from-days, Howard Hinnant).
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        u64::try_from((days * 86_400 + hh * 3600 + mm * 60 + ss) * 1000).ok()
    };
    go().unwrap_or(0)
}

const PREV: &str = "hasPreviousPage";

fn bad(what: &str) -> String {
    format!("unreadable answer from GitHub: {what}")
}

fn comment(v: &Value, time_key: &str) -> Result<GhComment, String> {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let id = s("id").ok_or_else(|| bad("a comment has no id"))?;
    let body = s("body").ok_or_else(|| bad("a comment has no body"))?;
    let (author, typename) = match v.get("author") {
        Some(Value::Object(a)) => (
            a.get("login").and_then(Value::as_str).unwrap_or("ghost"),
            a.get("__typename").and_then(Value::as_str).unwrap_or(""),
        ),
        Some(Value::Null) | None => ("ghost", ""),
        Some(_) => return Err(bad("an author is not an object")),
    };
    Ok(GhComment {
        id: id.to_string(),
        author: author.to_string(),
        bot: typename == "Bot" || author.ends_with("[bot]"),
        body: body.to_string(),
        created_ms: s(time_key).map_or(0, parse_time),
        url: s("url").unwrap_or("").to_string(),
    })
}

/// The list of a connection, and whether GitHub has more than it gave (`flag` of its
/// `pageInfo`). A missing `pageInfo` or flag is an error: never a silently whole read.
fn nodes<'a>(v: &'a Value, what: &str, flag: &str, truncated: &mut bool) -> Result<&'a Vec<Value>, String> {
    let more = v
        .get("pageInfo")
        .and_then(|p| p.get(flag))
        .and_then(Value::as_bool)
        .ok_or_else(|| bad(&format!("{what} has no pageInfo")))?;
    *truncated |= more;
    v.get("nodes").and_then(Value::as_array).ok_or_else(|| bad(&format!("{what} is not a list")))
}

/// Read `gh api graphql`'s answer. All or nothing: any `errors`, a missing
/// part or a list that is not a list is an `Err` that names the fault on one line.
pub fn parse_read(out: &str) -> Result<PrRead, String> {
    let v: Value = serde_json::from_str(out.trim()).map_err(|e| bad(&one_line(&e.to_string())))?;
    if let Some(errs) = v.get("errors").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        let msg = errs[0].get("message").and_then(Value::as_str).unwrap_or("no message");
        let msg: String = one_line(msg).chars().take(200).collect();
        return Err(format!("GitHub answered with an error: {msg}"));
    }
    let data = v.get("data").filter(|d| d.is_object()).ok_or_else(|| bad("no data"))?;
    let pr = data
        .get("repository")
        .and_then(|r| r.get("pullRequest"))
        .filter(|p| p.is_object())
        .ok_or_else(|| bad("no pull request"))?;
    let viewer = data
        .get("viewer")
        .and_then(|x| x.get("login"))
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
        .ok_or_else(|| bad("no viewer login"))?
        .to_string();
    let draft = pr.get("isDraft").and_then(Value::as_bool).ok_or_else(|| bad("no isDraft"))?;
    let state = match pr.get("state").and_then(Value::as_str) {
        Some("OPEN") if draft => "draft",
        Some("OPEN") => "open",
        Some("MERGED") => "merged",
        Some("CLOSED") => "closed",
        _ => return Err(bad("unknown state")),
    }
    .to_string();
    let part = |k: &str| pr.get(k).ok_or_else(|| bad(&format!("no {k}")));
    let mut truncated = false;
    let comments = nodes(part("comments")?, "comments", PREV, &mut truncated)?
        .iter()
        .map(|c| comment(c, "createdAt"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut reviews = Vec::new();
    for r in nodes(part("reviews")?, "reviews", PREV, &mut truncated)? {
        let st = r.get("state").and_then(Value::as_str).ok_or_else(|| bad("a review has no state"))?;
        let c = comment(r, "submittedAt")?;
        if st != "PENDING" && !c.body.trim().is_empty() {
            reviews.push(c);
        }
    }
    let mut threads = Vec::new();
    for t in nodes(part("reviewThreads")?, "reviewThreads", PREV, &mut truncated)? {
        let id = t.get("id").and_then(Value::as_str).ok_or_else(|| bad("a thread has no id"))?;
        let resolved = t.get("isResolved").and_then(Value::as_bool).ok_or_else(|| bad("a thread has no isResolved"))?;
        let path = t.get("path").and_then(Value::as_str).unwrap_or("").to_string();
        let line = t.get("line").and_then(Value::as_u64).and_then(|l| u32::try_from(l).ok());
        let inner = t.get("comments").ok_or_else(|| bad("a thread has no comments"))?;
        let cs = nodes(inner, "a thread's comments", "hasNextPage", &mut truncated)?
            .iter()
            .map(|c| comment(c, "createdAt"))
            .collect::<Result<Vec<_>, _>>()?;
        threads.push(GhThread { id: id.to_string(), path, line, resolved, comments: cs });
    }
    Ok(PrRead { viewer, state, comments, reviews, threads, truncated })
}

/// Read a PR through `gh`. `url` must have passed `delivery::is_project_pr_url`.
pub fn read(gh: &dyn Gh, url: &str) -> Result<PrRead, String> {
    let (owner, name, number) = pr_parts(url).ok_or_else(|| format!("`{}` is not a PR link", one_line(url)))?;
    parse_read(&gh.run(&read_argv(&owner, &name, number))?)
}

/// `gh pr comment <url> --repo <repo> --body-file <file>`.
pub fn comment_argv(url: &str, repo: &str, body_file: &Path) -> Vec<String> {
    vec![
        "pr".into(),
        "comment".into(),
        url.into(),
        "--repo".into(),
        repo.into(),
        "--body-file".into(),
        body_file.display().to_string(),
    ]
}

/// The first `https://github.com/` link in `out` that has `#issuecomment-`.
pub fn posted_url(out: &str) -> Option<String> {
    out.split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '"' | '\'' | ',' | '.')))
        .find(|w| w.starts_with("https://github.com/") && w.contains("#issuecomment-"))
        .map(String::from)
}

/// Post `body` as a comment on the PR. `Ok(None)`: it went through but no link was printed.
pub fn post(gh: &dyn Gh, url: &str, repo: &str, body: &str) -> Result<Option<String>, String> {
    let same = pr_parts(url).is_some_and(|(o, n, _)| format!("{o}/{n}").eq_ignore_ascii_case(repo));
    if !same {
        return Err(format!("refusing to comment: `{}` is not a PR link of repo `{}`", one_line(url), one_line(repo)));
    }
    with_body_file(body, |f| gh.run(&comment_argv(url, repo, f))).map(|out| posted_url(&out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::pr_parts;
    use std::cell::RefCell;

    const OK: &str = r#"{"data":{"viewer":{"login":"me"},"repository":{"pullRequest":{
      "state":"MERGED","isDraft":false,
      "comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[
        {"id":"IC_1","author":{"login":"rustbot","__typename":"User"},"body":"Thanks","createdAt":"2026-11-04T22:49:16Z","url":"https://github.com/o/r/pull/9#issuecomment-6644151119"},
        {"id":"IC_2","author":null,"body":"gone","createdAt":"nonsense","url":"https://github.com/o/r/pull/9#issuecomment-2"}]},
      "reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[
        {"id":"PRR_1","author":{"login":"cs","__typename":"User"},"body":"LGTM","state":"APPROVED","submittedAt":"2026-11-05T13:12:44Z","url":"https://github.com/o/r/pull/9#pullrequestreview-1"},
        {"id":"PRR_2","author":{"login":"cs","__typename":"User"},"body":"   ","state":"COMMENTED","submittedAt":"2026-11-05T13:12:44Z","url":"u2"},
        {"id":"PRR_3","author":{"login":"cs","__typename":"User"},"body":"draft one","state":"PENDING","submittedAt":null,"url":"u3"},
        {"id":"PRR_4","author":{"login":"cs","__typename":"User"},"body":"","state":"CHANGES_REQUESTED","submittedAt":"2026-11-05T13:12:44Z","url":"u4"}]},
      "reviewThreads":{"pageInfo":{"hasPreviousPage":false},"nodes":[
        {"id":"PRRT_1","isResolved":false,"isOutdated":false,"path":"src/a.rs","line":133,"comments":{"pageInfo":{"hasNextPage":false},"nodes":[
          {"id":"PRRC_1","author":{"login":"cs","__typename":"User"},"body":"fix","createdAt":"2026-11-06T10:00:54Z","url":"https://github.com/o/r/pull/9#discussion_r1"}]}},
        {"id":"PRRT_2","isResolved":true,"isOutdated":true,"path":"src/main.rs","line":null,"comments":{"pageInfo":{"hasNextPage":false},"nodes":[
          {"id":"PRRC_2","author":{"login":"cs","__typename":"User"},"body":"a","createdAt":"2026-11-06T10:00:54Z","url":"d2"},
          {"id":"PRRC_3","author":{"login":"cd","__typename":"User"},"body":"b","createdAt":"2026-11-06T10:08:00Z","url":"d3"}]}}]}
    }}}}"#;

    fn with_pr(pr: &str) -> String {
        format!(r#"{{"data":{{"viewer":{{"login":"me"}},"repository":{{"pullRequest":{pr}}}}}}}"#)
    }

    #[test]
    fn parse_read_reads_comments_reviews_and_threads() {
        let r = parse_read(OK).unwrap();
        assert_eq!(r.viewer, "me");
        assert_eq!(r.state, "merged");
        assert_eq!(r.comments.len(), 2);
        let c = &r.comments[0];
        assert_eq!((c.id.as_str(), c.author.as_str(), c.body.as_str()), ("IC_1", "rustbot", "Thanks"));
        assert!(!c.bot);
        assert_eq!(c.created_ms, 1_793_832_556_000);
        assert_eq!(c.url, "https://github.com/o/r/pull/9#issuecomment-6644151119");
        assert_eq!(r.comments[1].author, "ghost");
        assert_eq!(r.comments[1].created_ms, 0);
        assert_eq!(r.reviews.len(), 1);
        assert_eq!(r.reviews[0].id, "PRR_1");
        assert_eq!(r.reviews[0].created_ms, 1_793_884_364_000);
        assert_eq!(r.threads.len(), 2);
        let t = &r.threads[0];
        assert_eq!((t.id.as_str(), t.path.as_str(), t.line, t.resolved), ("PRRT_1", "src/a.rs", Some(133), false));
        assert_eq!(t.comments.len(), 1);
        assert_eq!(t.comments[0].url, "https://github.com/o/r/pull/9#discussion_r1");
        assert_eq!(r.threads[1].line, None);
        assert!(r.threads[1].resolved);
        assert_eq!(r.threads[1].comments.len(), 2);
    }

    fn parse_with(from: &str, to: &str) -> Result<PrRead, String> {
        assert!(OK.contains(from), "{from}");
        parse_read(&OK.replacen(from, to, 1))
    }

    #[test]
    fn a_whole_read_is_not_truncated() {
        assert!(!parse_read(OK).unwrap().truncated);
    }

    #[test]
    fn a_list_with_an_earlier_page_marks_the_read_truncated() {
        for list in ["comments", "reviews", "reviewThreads"] {
            let from = format!(r#""{list}":{{"pageInfo":{{"hasPreviousPage":false}}"#);
            let to = format!(r#""{list}":{{"pageInfo":{{"hasPreviousPage":true}}"#);
            assert!(parse_with(&from, &to).unwrap().truncated, "{list}");
        }
    }

    #[test]
    fn a_thread_with_more_comments_marks_the_read_truncated() {
        let r = parse_with(r#""pageInfo":{"hasNextPage":false}"#, r#""pageInfo":{"hasNextPage":true}"#).unwrap();
        assert!(r.truncated);
        assert_eq!(r.threads.len(), 2);
    }

    #[test]
    fn a_missing_page_info_is_an_error() {
        for (from, to) in [
            (r#""comments":{"pageInfo":{"hasPreviousPage":false},"#, r#""comments":{"#),
            (r#""reviews":{"pageInfo":{"hasPreviousPage":false},"#, r#""reviews":{"#),
            (r#""reviewThreads":{"pageInfo":{"hasPreviousPage":false},"#, r#""reviewThreads":{"#),
            (r#""comments":{"pageInfo":{"hasNextPage":false},"#, r#""comments":{"#),
            (r#""pageInfo":{"hasPreviousPage":false}"#, r#""pageInfo":{}"#),
        ] {
            let e = parse_with(from, to).unwrap_err();
            assert!(e.contains("pageInfo"), "{e}");
        }
    }

    #[test]
    fn a_pending_review_is_left_out() {
        let r = parse_read(OK).unwrap();
        assert!(r.reviews.iter().all(|x| x.id != "PRR_3"));
        // An empty or blank body is left out too.
        assert!(r.reviews.iter().all(|x| x.id != "PRR_2" && x.id != "PRR_4"));
    }

    #[test]
    fn a_bot_author_is_marked() {
        let pr = r#"{"state":"OPEN","isDraft":false,
          "comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[
            {"id":"a","author":{"login":"github-actions","__typename":"Bot"},"body":"x","createdAt":"2026-11-04T22:49:16Z","url":"u"},
            {"id":"b","author":{"login":"dependabot[bot]","__typename":"User"},"body":"x","createdAt":"2026-11-04T22:49:16Z","url":"u"},
            {"id":"c","author":{"login":"person","__typename":"User"},"body":"x","createdAt":"2026-11-04T22:49:16Z","url":"u"}]},
          "reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviewThreads":{"pageInfo":{"hasPreviousPage":false},"nodes":[]}}"#;
        let r = parse_read(&with_pr(pr)).unwrap();
        assert_eq!(r.comments.iter().map(|c| c.bot).collect::<Vec<_>>(), vec![true, true, false]);
    }

    #[test]
    fn a_draft_pr_reads_as_draft() {
        let empty = r#""comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviewThreads":{"pageInfo":{"hasPreviousPage":false},"nodes":[]}"#;
        let st = |s: &str, d: bool| parse_read(&with_pr(&format!(r#"{{"state":"{s}","isDraft":{d},{empty}}}"#))).map(|r| r.state);
        assert_eq!(st("OPEN", true), Ok("draft".into()));
        assert_eq!(st("OPEN", false), Ok("open".into()));
        assert_eq!(st("CLOSED", false), Ok("closed".into()));
        assert_eq!(st("MERGED", false), Ok("merged".into()));
        assert!(st("WEIRD", false).is_err());
    }

    #[test]
    fn an_errors_answer_is_an_error() {
        let with_errors = OK.replacen(
            r#"{"data""#,
            r#"{"errors":[{"type":"EXCESSIVE_PAGINATION","message":"Requesting 101 records"}],"data""#,
            1,
        );
        let e = parse_read(&with_errors).unwrap_err();
        assert!(!e.contains('\n'), "{e}");
        assert!(e.contains("Requesting 101 records"), "{e}");
        assert!(e.len() < 300, "{e}");
        // An empty errors array is not an error.
        let empty_errors = OK.replacen(r#"{"data""#, r#"{"errors":[],"data""#, 1);
        assert!(parse_read(&empty_errors).is_ok());
    }

    #[test]
    fn a_cut_off_answer_is_an_error() {
        assert!(parse_read(&OK[..OK.len() / 2]).is_err());
        assert!(parse_read("").is_err());
        assert!(parse_read("{}").is_err());
        assert!(parse_read(r#"{"data":{}}"#).is_err());
        // A list that is not a list.
        let bad = with_pr(r#"{"state":"OPEN","isDraft":false,"comments":{"pageInfo":{"hasPreviousPage":false},"nodes":"x"},"reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviewThreads":{"pageInfo":{"hasPreviousPage":false},"nodes":[]}}"#);
        assert!(parse_read(&bad).is_err());
        // A missing list.
        let none = with_pr(r#"{"state":"OPEN","isDraft":false,"comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[]}}"#);
        assert!(parse_read(&none).is_err());
    }

    #[test]
    fn a_missing_pull_request_is_an_error() {
        let out = r#"{"data":{"viewer":{"login":"me"},"repository":{"pullRequest":null}},"errors":[{"type":"NOT_FOUND","path":["repository","pullRequest"],"message":"Could not resolve to a PullRequest with the number of 99999999."}]}"#;
        let e = parse_read(out).unwrap_err();
        assert!(e.contains("Could not resolve"), "{e}");
        assert!(!e.contains('\n'));
        // Without errors, a null pullRequest is still an error.
        assert!(parse_read(&with_pr("null")).is_err());
    }

    #[test]
    fn read_argv_passes_owner_name_and_number_as_variables() {
        let a = read_argv("rust-lang", "rust-clippy", 17977);
        assert_eq!(&a[..2], ["api", "graphql"]);
        let pair = |x: &str| {
            let i = a.iter().position(|s| s == x).unwrap();
            (a[i - 1].as_str(), x.to_string())
        };
        assert_eq!(pair("owner=rust-lang"), ("-f", "owner=rust-lang".to_string()));
        assert_eq!(pair("name=rust-clippy"), ("-f", "name=rust-clippy".to_string()));
        assert_eq!(pair("number=17977"), ("-F", "number=17977".to_string()));
        // Values `-F` would convert or read from a file stay raw strings.
        let n = read_argv("null", "@x", 1);
        assert_eq!(pair_in(&n, "owner=null"), "-f");
        assert_eq!(pair_in(&n, "name=@x"), "-f");
        let q = a.iter().position(|s| s.starts_with("query=")).unwrap();
        assert_eq!(a[q - 1], "-f");
        assert!(a[q].contains("pullRequest(number: $number)"));
        assert!(a[q].contains("comments(last: 100)") && a[q].contains("reviews(last: 100)"));
        assert!(a[q].contains("reviewThreads(last: 100)") && a[q].contains("comments(first: 100)"));
        // Owner and name are never spliced into the query text.
        assert!(!a[q].contains("rust-lang") && !a[q].contains("17977"));
        for bad in ["mutation", "merge", "edit"] {
            assert!(!a[q].contains(bad), "{bad}");
        }
    }

    fn pair_in(a: &[String], x: &str) -> String {
        let i = a.iter().position(|s| s == x).unwrap();
        a[i - 1].clone()
    }

    #[test]
    fn a_missing_viewer_is_an_error() {
        let pr = r#"{"state":"OPEN","isDraft":false,"comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[]},"reviewThreads":{"pageInfo":{"hasPreviousPage":false},"nodes":[]}}"#;
        let with = |viewer: &str| format!(r#"{{"data":{viewer}"repository":{{"pullRequest":{pr}}}}}}}"#);
        assert!(parse_read(&with(r#"{"viewer":{"login":"me"},"#)).is_ok());
        for v in [r#"{"#, r#"{"viewer":null,"#, r#"{"viewer":{},"#, r#"{"viewer":{"login":null},"#, r#"{"viewer":{"login":5},"#, r#"{"viewer":{"login":""},"#] {
            let e = parse_read(&with(v)).unwrap_err();
            assert!(e.contains("viewer") && !e.contains('\n'), "{v}: {e}");
        }
    }

    #[test]
    fn post_refuses_a_repo_that_is_not_the_links() {
        let g = fake(Ok("https://github.com/o/r/pull/9#issuecomment-5".into()));
        let e = post(&g, "https://github.com/o/r/pull/9", "x/y", "b").unwrap_err();
        assert!(e.contains("x/y") && !e.contains('\n'), "{e}");
        assert!(post(&g, "https://github.com/o/r/issues/9", "o/r", "b").is_err());
        assert!(post(&g, "not a link", "o/r", "b").is_err());
        assert!(g.calls.borrow().is_empty());
        // The same repo in another case is accepted.
        assert!(post(&g, "https://github.com/O/R/pull/9", "o/r", "b").is_ok());
        assert!(!g.calls.borrow().is_empty());
    }

    #[test]
    fn comment_argv_names_the_repo_and_a_body_file() {
        let a = comment_argv("https://github.com/o/r/pull/9", "o/r", Path::new("/t/b.md"));
        let want: Vec<String> =
            ["pr", "comment", "https://github.com/o/r/pull/9", "--repo", "o/r", "--body-file", "/t/b.md"].iter().map(|s| s.to_string()).collect();
        assert_eq!(a, want);
    }

    #[test]
    fn posted_url_reads_the_comment_link() {
        assert_eq!(
            posted_url("https://github.com/o/r/pull/9#issuecomment-123\n").as_deref(),
            Some("https://github.com/o/r/pull/9#issuecomment-123")
        );
        assert_eq!(
            posted_url("Creating comment...\nhttps://github.com/o/r/pull/9#issuecomment-7 done").as_deref(),
            Some("https://github.com/o/r/pull/9#issuecomment-7")
        );
        assert_eq!(posted_url("https://github.com/o/r/pull/9\n"), None);
        assert_eq!(posted_url("https://example.com/x#issuecomment-1"), None);
        assert_eq!(posted_url(""), None);
    }

    #[test]
    fn pr_parts_reads_owner_name_and_number() {
        assert_eq!(pr_parts("https://github.com/o/r/pull/9"), Some(("o".into(), "r".into(), 9)));
        assert_eq!(
            pr_parts("https://github.com/rust-lang/rust-clippy/pull/17977"),
            Some(("rust-lang".into(), "rust-clippy".into(), 17977))
        );
        assert_eq!(pr_parts("https://github.com/pull/pull/pull/3"), Some(("pull".into(), "pull".into(), 3)));
    }

    #[test]
    fn pr_parts_refuses_what_is_not_a_pr_link() {
        for bad in [
            "",
            "https://github.com/o/r/pull/",
            "https://github.com/o/r/pull/9x",
            "https://github.com/o/r/issues/9",
            "https://github.com/o/pull/9",
            "https://github.com/o/r/x/pull/9",
            "http://github.com/o/r/pull/9",
            "https://gitlab.com/o/r/pull/9",
            "https://github.com/o/r/pull/9/files",
            "https://github.com/o/r/pull/99999999999999999999999",
        ] {
            assert_eq!(pr_parts(bad), None, "{bad}");
        }
    }

    struct Fake {
        calls: RefCell<Vec<Vec<String>>>,
        answer: Result<String, String>,
        file_seen: RefCell<Option<(String, bool)>>,
    }
    impl Gh for Fake {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.borrow_mut().push(args.to_vec());
            if let Some(i) = args.iter().position(|a| a == "--body-file") {
                let p = &args[i + 1];
                *self.file_seen.borrow_mut() = Some((std::fs::read_to_string(p).unwrap(), true));
                self.calls.borrow_mut().push(vec![p.clone()]);
            }
            self.answer.clone()
        }
    }
    fn fake(answer: Result<String, String>) -> Fake {
        Fake { calls: RefCell::new(vec![]), answer, file_seen: RefCell::new(None) }
    }

    #[test]
    fn read_asks_for_the_link_s_own_pr_and_parses() {
        let g = fake(Ok(OK.to_string()));
        let r = read(&g, "https://github.com/o/r/pull/9").unwrap();
        assert_eq!(r.state, "merged");
        assert_eq!(g.calls.borrow()[0], read_argv("o", "r", 9));
        assert!(read(&g, "https://github.com/o/r/issues/9").is_err());
        assert_eq!(g.calls.borrow().len(), 1);
        assert!(read(&fake(Err("boom".into())), "https://github.com/o/r/pull/9").is_err());
    }

    #[test]
    fn post_writes_the_body_to_a_file_and_removes_it() {
        let g = fake(Ok("https://github.com/o/r/pull/9#issuecomment-5\n".into()));
        let r = post(&g, "https://github.com/o/r/pull/9", "o/r", "hello").unwrap();
        assert_eq!(r.as_deref(), Some("https://github.com/o/r/pull/9#issuecomment-5"));
        assert_eq!(g.file_seen.borrow().clone().unwrap().0, "hello");
        let path = g.calls.borrow()[1][0].clone();
        assert!(!Path::new(&path).exists());
        let g = fake(Ok("done\n".into()));
        assert_eq!(post(&g, "https://github.com/o/r/pull/9", "o/r", "x"), Ok(None));
        let g = fake(Err("no".into()));
        assert!(post(&g, "https://github.com/o/r/pull/9", "o/r", "x").is_err());
    }

    /// The UI test copy's seed template (`tools/uitest/templates/seed-comments.json`)
    /// is an answer this parser accepts, with what the Feedback block's look needs.
    #[test]
    fn the_uitest_seed_template_is_a_read_the_parser_accepts() {
        let r = parse_read(include_str!("../../tools/uitest/templates/seed-comments.json")).unwrap();
        assert_eq!((r.state.as_str(), r.truncated), ("open", false));
        assert!(r.comments.iter().any(|c| !c.bot) && r.comments.iter().any(|c| c.bot));
        assert!(r.comments.iter().any(|c| c.body.lines().count() > 2), "one long enough to cut to two lines");
        assert!(r.reviews.iter().any(|c| !c.body.trim().is_empty()));
        assert!(r.threads.iter().any(|t| !t.path.is_empty() && t.line.is_some()));
        assert!(r.threads.iter().any(|t| !t.path.is_empty() && t.line.is_none()), "an outdated thread");
        assert_ne!(r.viewer, "");
    }
}
