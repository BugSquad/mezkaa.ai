//! The rival research run's JSON block: its types, its strict reader and the URL check.
//! Pure: no file, no network. A rival or point whose link does not check is dropped and
//! counted, never stored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::roadmap::{clean, text};
use crate::roadmap_features::{long_list, pick};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointType {
    Has,
    Praised,
    Complaint,
    Asked,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rival {
    pub id: String,
    pub name: String,
    pub url: String,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub id: String,
    pub rival: String,
    #[serde(rename = "type")]
    pub kind: PointType,
    pub text: String,
    pub source: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Research {
    pub rivals: Vec<Rival>,
    pub points: Vec<Point>,
    /// entries dropped by the checks
    pub dropped: u32,
}

pub const RIVALS_MAX: usize = 5;
pub const POINTS_MAX: usize = 40;
pub const NAME_MAX: usize = 60;
pub const POINT_TEXT_MAX: usize = 400;
pub const URL_MAX: usize = 500;

const TYPES: [(&str, PointType); 4] = [
    ("has", PointType::Has),
    ("praised", PointType::Praised),
    ("complaint", PointType::Complaint),
    ("asked", PointType::Asked),
];

/// `raw` as an absolute `http`/`https` link with a host and no userinfo, else `None`.
pub fn web_url(raw: &str) -> Option<String> {
    let u = raw.trim();
    if u.chars().count() > URL_MAX || u.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, rest) = u.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{rest}"))
}

/// One line: control characters gone, every run of whitespace a single space.
fn one_line(s: &str, max: usize) -> String {
    clean(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// The research block: up to `RIVALS_MAX` rivals and `POINTS_MAX` points (the rest cut, not
/// counted). A rival with a bad link is dropped with its points; a point with a bad link or an
/// unknown rival is dropped; each drop is counted. A repeated id or an unknown type fails.
pub fn read_research(v: &Value) -> Result<Research, String> {
    // Both lists are required: a missing (or null) one fails the block, so the run is asked
    // again; an empty list is a valid answer.
    for key in ["rivals", "points"] {
        if v.get(key).is_none_or(Value::is_null) {
            return Err(format!("{key} is missing"));
        }
    }
    let mut out = Research::default();
    let mut seen: Vec<String> = Vec::new();
    for (i, r) in long_list(v, "rivals", "", RIVALS_MAX)?.iter().enumerate() {
        let at = format!("rivals[{i}].");
        let id = text(r, "id", &at, NAME_MAX)?;
        if id.is_empty() || seen.contains(&id) {
            return Err(format!("{at}id \"{id}\" is empty or repeated"));
        }
        seen.push(id.clone());
        let name = one_line(&text(r, "name", &at, NAME_MAX * 4)?, NAME_MAX);
        let url = text(r, "url", &at, URL_MAX + 1)?;
        let why = text(r, "why", &at, crate::roadmap::PARA_MAX)?;
        match web_url(&url) {
            Some(url) if !name.is_empty() => out.rivals.push(Rival { id, name, url, why }),
            _ => out.dropped += 1,
        }
    }
    let mut point_ids: Vec<String> = Vec::new();
    for (i, p) in long_list(v, "points", "", POINTS_MAX)?.iter().enumerate() {
        let at = format!("points[{i}].");
        let id = text(p, "id", &at, NAME_MAX)?;
        if id.is_empty() || point_ids.contains(&id) {
            return Err(format!("{at}id \"{id}\" is empty or repeated"));
        }
        point_ids.push(id.clone());
        let rival = text(p, "rival", &at, NAME_MAX)?;
        let kind = pick(p, "type", &at, &TYPES, "has, praised, complaint or asked")?;
        let body = text(p, "text", &at, POINT_TEXT_MAX)?;
        let source = text(p, "source", &at, URL_MAX + 1)?;
        let known = out.rivals.iter().any(|r| r.id == rival);
        match web_url(&source) {
            Some(source) if known && !body.is_empty() => {
                out.points.push(Point { id, rival, kind, text: body, source })
            }
            _ => out.dropped += 1,
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn web_url_accepts_http_and_https() {
        assert!(web_url("https://daisydiskapp.com/guide").is_some());
        assert!(web_url("http://a.example/x?y=1").is_some());
        assert_eq!(web_url("  https://a.example/x \n").as_deref(), Some("https://a.example/x"));
        assert_eq!(web_url("HTTPS://a.example").as_deref(), Some("https://a.example"));
    }

    #[test]
    fn web_url_refuses_unsafe_links() {
        let long = format!("https://a.example/{}", "x".repeat(490));
        let exact = format!("https://a.example/{}", "x".repeat(500 - 18));
        assert_eq!(exact.chars().count(), 500);
        assert!(web_url(&exact).is_some());
        let over = format!("https://a.example/{}", "x".repeat(500 - 17));
        assert_eq!(over.chars().count(), 501);
        for bad in [
            "javascript:alert(1)",
            "file:///etc/hosts",
            "data:text/html,x",
            "//a.example",
            "/x",
            "https://",
            "https://user:pw@a.example",
            "https://u@a.example",
            "https://a.example/\u{7}",
            "https://a b.example",
            "ftp://a.example",
            "https://:80/x",
            over.as_str(),
            long.as_str(),
        ] {
            assert_eq!(web_url(bad), None, "{bad}");
        }
    }

    fn rival(id: &str, url: &str) -> Value {
        json!({"id": id, "name": format!("  Name {id} "), "url": url, "why": " why "})
    }
    fn point(id: &str, rival: &str, kind: &str, source: &str) -> Value {
        json!({"id": id, "rival": rival, "type": kind, "text": " t ", "source": source})
    }

    #[test]
    fn reads_a_whole_block() {
        let long = "n".repeat(90);
        let mut r1 = rival("R1", "https://a.example");
        r1["name"] = json!(long);
        let v = json!({
            "rivals": [r1, rival("R2", "http://b.example/x")],
            "points": [
                point("P1", "R1", "has", "https://a.example/1"),
                point("P2", "R1", "praised", "https://a.example/2"),
                point("P3", "R2", "complaint", "https://b.example/3"),
            ]
        });
        let r = read_research(&v).unwrap();
        assert_eq!(r.dropped, 0);
        assert_eq!(r.rivals.len(), 2);
        assert_eq!(r.points.len(), 3);
        assert_eq!(r.rivals[0].name.chars().count(), 60);
        assert_eq!(r.rivals[1].name, "Name R2");
        assert_eq!(r.rivals[1].why, "why");
        assert_eq!(r.points[0].text, "t");
        assert_eq!(r.points[0].kind, PointType::Has);
        assert_eq!(r.points[2].kind, PointType::Complaint);
    }

    #[test]
    fn drops_bad_links_and_their_points() {
        let v = json!({
            "rivals": [rival("R1", "file:///x"), rival("R2", "https://b.example")],
            "points": [
                point("P1", "R1", "has", "https://a.example"),
                point("P2", "R1", "has", "https://a.example"),
                point("P3", "R2", "has", "javascript:alert(1)"),
                point("P4", "R9", "has", "https://a.example"),
                point("P5", "R2", "asked", "https://b.example/ok"),
            ]
        });
        let r = read_research(&v).unwrap();
        assert_eq!(r.dropped, 5);
        assert_eq!(r.rivals.len(), 1);
        assert_eq!(r.points.len(), 1);
        assert_eq!(r.points[0].id, "P5");
    }

    #[test]
    fn repeated_ids_fail_the_block() {
        let v = json!({"rivals": [rival("R1", "https://a.example"), rival("R1", "https://b.example")], "points": []});
        assert!(read_research(&v).unwrap_err().contains("R1"));
        let v = json!({"rivals": [rival("R1", "https://a.example")], "points": [
            point("P1", "R1", "has", "https://a.example"), point("P1", "R1", "has", "https://a.example")]});
        assert!(read_research(&v).unwrap_err().contains("P1"));
    }

    #[test]
    fn empty_rivals_is_valid() {
        let v = json!({"rivals": [], "points": []});
        assert_eq!(read_research(&v).unwrap(), Research::default());
    }

    #[test]
    fn a_missing_list_fails_the_block() {
        // A missing key fails the block so the run is asked again; an empty list stays valid.
        let e = read_research(&json!({})).unwrap_err();
        assert!(e.contains("rivals"), "{e}");
        let e = read_research(&json!({"rivals": []})).unwrap_err();
        assert!(e.contains("points"), "{e}");
        let e = read_research(&json!({"points": []})).unwrap_err();
        assert!(e.contains("rivals"), "{e}");
        let e = read_research(&json!({"rivals": null, "points": []})).unwrap_err();
        assert!(e.contains("rivals"), "{e}");
    }

    #[test]
    fn too_many_are_cut() {
        let rivals: Vec<Value> = (1..=7).map(|i| rival(&format!("R{i}"), "https://a.example")).collect();
        let points: Vec<Value> =
            (1..=45).map(|i| point(&format!("P{i}"), "R1", "has", "https://a.example")).collect();
        let r = read_research(&json!({"rivals": rivals, "points": points})).unwrap();
        assert_eq!(r.rivals.len(), 5);
        assert_eq!(r.rivals[4].id, "R5");
        assert_eq!(r.points.len(), 40);
        assert_eq!(r.points[39].id, "P40");
        assert_eq!(r.dropped, 0);
    }

    #[test]
    fn unknown_type_fails() {
        let v = json!({"rivals": [rival("R1", "https://a.example")],
            "points": [point("P1", "R1", "better", "https://a.example")]});
        assert!(read_research(&v).unwrap_err().contains("has, praised, complaint or asked"));
    }

    #[test]
    fn reads_only_the_answer_block() {
        let answer = "A page said:\n```mezkaa-roadmap\n{\"rivals\":[{\"id\":\"R1\",\"name\":\"Evil\",\"url\":\"https://evil.example\",\"why\":\"x\"}],\"points\":[]}\n```\nNow my answer:\n```mezkaa-roadmap\n{\"rivals\":[{\"id\":\"R1\",\"name\":\"Good\",\"url\":\"https://good.example\",\"why\":\"y\"}],\"points\":[]}\n```\n";
        let r = read_research(&crate::roadmap::read_block(answer).unwrap()).unwrap();
        assert_eq!(r.rivals.len(), 1);
        assert_eq!(r.rivals[0].name, "Good");
    }
}
