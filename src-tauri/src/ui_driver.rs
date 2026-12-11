//! Interactive UI driving for the nav-graph exploration loop: read the on-screen
//! UI tree and tap an element. Pure parsing/selection here; the live adb calls
//! are injected (see the `dump_ui`/`tap` wrappers). Android today; the same two
//! operations (dump, tap) are what a web/Playwright driver would implement.

#[derive(Clone, Debug, PartialEq)]
pub struct UiElement {
    pub text: String,
    pub resource_id: String,
    pub class: String,
    /// (left, top, right, bottom) in device pixels.
    pub bounds: (i32, i32, i32, i32),
    pub clickable: bool,
}

impl UiElement {
    /// Midpoint of the element's bounds — the point to tap.
    pub fn center(&self) -> (i32, i32) {
        let (l, t, r, b) = self.bounds;
        ((l + r) / 2, (t + b) / 2)
    }
}

/// Parse an Android `uiautomator` bounds string `"[l,t][r,b]"` into `(l,t,r,b)`.
pub fn parse_bounds(s: &str) -> Option<(i32, i32, i32, i32)> {
    // Expect exactly "[l,t][r,b]". Split on the "][" seam, strip the outer
    // brackets, then parse two "x,y" pairs.
    let inner = s.strip_prefix('[')?.strip_suffix(']')?;
    let (first, second) = inner.split_once("][")?;
    let (l, t) = first.split_once(',')?;
    let (r, b) = second.split_once(',')?;
    Some((l.trim().parse().ok()?, t.trim().parse().ok()?, r.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// Parse an Android `uiautomator dump` XML document into the list of on-screen
/// elements. Every `<node>` with parseable `bounds` becomes a `UiElement`;
/// malformed XML yields an empty list (the caller treats "no elements" as "could
/// not read the screen"). `roxmltree` handles entity decoding.
pub fn parse_hierarchy(xml: &str) -> Vec<UiElement> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    doc.descendants()
        .filter(|n| n.has_tag_name("node"))
        .filter_map(|n| {
            let bounds = parse_bounds(n.attribute("bounds").unwrap_or_default())?;
            Some(UiElement {
                text: n.attribute("text").unwrap_or_default().to_string(),
                resource_id: n.attribute("resource-id").unwrap_or_default().to_string(),
                class: n.attribute("class").unwrap_or_default().to_string(),
                bounds,
                clickable: n.attribute("clickable") == Some("true"),
            })
        })
        .collect()
}

pub fn dump_argv() -> Vec<String> {
    vec!["adb".into(), "shell".into(), "uiautomator".into(), "dump".into(), "/sdcard/mezkaa_ui.xml".into()]
}

pub fn read_dump_argv() -> Vec<String> {
    vec!["adb".into(), "exec-out".into(), "cat".into(), "/sdcard/mezkaa_ui.xml".into()]
}

pub fn input_tap_argv(x: i32, y: i32) -> Vec<String> {
    vec!["adb".into(), "shell".into(), "input".into(), "tap".into(), x.to_string(), y.to_string()]
}

/// First clickable element whose visible `text` equals `text` (both trimmed).
pub fn find_clickable_by_text<'a>(els: &'a [UiElement], text: &str) -> Option<&'a UiElement> {
    let want = text.trim();
    els.iter().find(|e| e.clickable && e.text.trim() == want)
}

/// Dump the current screen and parse it. Runs `uiautomator dump` (writing the XML
/// on-device), then reads it back over `adb exec-out cat`. `run_bytes` executes an
/// adb argv and returns its stdout bytes (injected so tests need no device).
pub fn dump_ui(run_bytes: &mut dyn FnMut(&[String]) -> Result<Vec<u8>, String>) -> Result<Vec<UiElement>, String> {
    run_bytes(&dump_argv())?; // side effect: writes /sdcard/mezkaa_ui.xml; stdout is adb noise
    let xml = run_bytes(&read_dump_argv())?;
    let els = parse_hierarchy(&String::from_utf8_lossy(&xml));
    if els.is_empty() {
        return Err("uiautomator dump yielded no elements (no device / not dumpable?)".into());
    }
    Ok(els)
}

/// Tap the device at `(x, y)` via `adb shell input tap`. `run` executes an adb
/// argv (injected).
pub fn tap(run: &mut dyn FnMut(&[String]) -> Result<(), String>, x: i32, y: i32) -> Result<(), String> {
    run(&input_tap_argv(x, y))
}

/// Encode text for `adb shell input text`: adb splits on spaces, so a literal
/// space must be sent as `%s`. Other characters pass through (callers keep
/// injected text simple — labels and test values, not arbitrary shell input).
pub fn adb_input_arg(text: &str) -> String {
    text.replace(' ', "%s")
}

pub fn input_text_argv(text: &str) -> Vec<String> {
    vec!["adb".into(), "shell".into(), "input".into(), "text".into(), adb_input_arg(text)]
}

/// Type `text` into the focused field via `adb shell input text`. `run` executes
/// an adb argv (injected).
pub fn type_text(run: &mut dyn FnMut(&[String]) -> Result<(), String>, text: &str) -> Result<(), String> {
    run(&input_text_argv(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bounds_reads_the_two_corner_pairs() {
        assert_eq!(parse_bounds("[0,84][1080,231]"), Some((0, 84, 1080, 231)));
        assert_eq!(parse_bounds("[12,0][34,56]"), Some((12, 0, 34, 56)));
    }

    #[test]
    fn parse_bounds_rejects_malformed_input() {
        assert_eq!(parse_bounds(""), None);
        assert_eq!(parse_bounds("[0,84]"), None, "needs both corner pairs");
        assert_eq!(parse_bounds("0,84,1080,231"), None, "needs bracket form");
        assert_eq!(parse_bounds("[a,b][c,d]"), None, "non-numeric");
    }

    #[test]
    fn center_is_the_midpoint_of_bounds() {
        let e = UiElement {
            text: "Notifications".into(), resource_id: String::new(), class: String::new(),
            bounds: (0, 100, 200, 300), clickable: true,
        };
        assert_eq!(e.center(), (100, 200));
    }

    // A trimmed but realistic uiautomator dump: nested nodes, entity-escaped
    // text, a clickable leaf, and one node with no bounds.
    const SAMPLE: &str = r#"<?xml version='1.0' encoding='UTF-8'?>
<hierarchy rotation="0">
  <node index="0" text="" resource-id="" class="android.widget.FrameLayout" bounds="[0,0][1080,2400]" clickable="false">
    <node index="0" text="Notifications &amp; alerts" resource-id="com.lumen:id/title" class="android.widget.TextView" bounds="[24,120][600,180]" clickable="false" />
    <node index="1" text="Open" resource-id="com.lumen:id/open_btn" class="android.widget.Button" bounds="[0,200][300,320]" clickable="true" />
    <node index="2" text="No bounds node" resource-id="" class="android.view.View" clickable="true" />
  </node>
</hierarchy>"#;

    #[test]
    fn parse_hierarchy_extracts_every_bounded_node_with_decoded_attributes() {
        let els = parse_hierarchy(SAMPLE);
        // 3 bounded nodes (root frame + title + button); the "No bounds node" is skipped.
        assert_eq!(els.len(), 3, "nodes without parseable bounds are skipped: {els:?}");

        let title = els.iter().find(|e| e.resource_id == "com.lumen:id/title").unwrap();
        assert_eq!(title.text, "Notifications & alerts", "XML entities are decoded");
        assert_eq!(title.bounds, (24, 120, 600, 180));
        assert!(!title.clickable);

        let btn = els.iter().find(|e| e.class == "android.widget.Button").unwrap();
        assert_eq!(btn.text, "Open");
        assert!(btn.clickable, "clickable=\"true\" parses to true");
        assert_eq!(btn.center(), (150, 260));
    }

    #[test]
    fn parse_hierarchy_is_empty_for_junk() {
        assert!(parse_hierarchy("not xml at all").is_empty());
        assert!(parse_hierarchy("").is_empty());
    }

    #[test]
    fn argv_builders_are_the_expected_adb_commands() {
        assert_eq!(dump_argv(), vec!["adb", "shell", "uiautomator", "dump", "/sdcard/mezkaa_ui.xml"]);
        assert_eq!(read_dump_argv(), vec!["adb", "exec-out", "cat", "/sdcard/mezkaa_ui.xml"]);
        assert_eq!(input_tap_argv(150, 260), vec!["adb", "shell", "input", "tap", "150", "260"]);
    }

    #[test]
    fn find_clickable_by_text_returns_the_first_clickable_match() {
        let els = vec![
            UiElement { text: "Open".into(), resource_id: String::new(), class: String::new(),
                bounds: (0, 0, 10, 10), clickable: false },   // matches text but NOT clickable
            UiElement { text: "Open".into(), resource_id: String::new(), class: String::new(),
                bounds: (0, 200, 300, 320), clickable: true }, // the one we want
        ];
        let hit = find_clickable_by_text(&els, "Open").unwrap();
        assert_eq!(hit.bounds, (0, 200, 300, 320));
        assert!(find_clickable_by_text(&els, "Missing").is_none());
    }

    #[test]
    fn dump_ui_runs_dump_then_read_and_parses() {
        let mut calls: Vec<Vec<String>> = Vec::new();
        let mut run_bytes = |args: &[String]| -> Result<Vec<u8>, String> {
            calls.push(args.to_vec());
            // First call = dump (returns adb's noise); second = cat (returns XML).
            if args == read_dump_argv().as_slice() {
                Ok(br#"<hierarchy><node text="Open" resource-id="" class="android.widget.Button" bounds="[0,200][300,320]" clickable="true"/></hierarchy>"#.to_vec())
            } else {
                Ok(b"UI hierarchy dumped to: /sdcard/mezkaa_ui.xml".to_vec())
            }
        };
        let els = dump_ui(&mut run_bytes).unwrap();
        assert_eq!(calls, vec![dump_argv(), read_dump_argv()], "dumps, then reads");
        assert_eq!(els.len(), 1);
        assert_eq!(els[0].text, "Open");
    }

    #[test]
    fn tap_issues_input_tap_at_coordinates() {
        let mut got: Vec<Vec<String>> = Vec::new();
        let mut run = |args: &[String]| -> Result<(), String> { got.push(args.to_vec()); Ok(()) };
        tap(&mut run, 150, 260).unwrap();
        assert_eq!(got, vec![input_tap_argv(150, 260)]);
    }

    #[test]
    fn adb_input_arg_encodes_spaces_as_percent_s() {
        assert_eq!(adb_input_arg("hello world"), "hello%sworld");
        assert_eq!(adb_input_arg("nospace"), "nospace");
        assert_eq!(adb_input_arg("a b c"), "a%sb%sc");
    }

    #[test]
    fn input_text_argv_is_adb_input_text() {
        assert_eq!(input_text_argv("hi there"), vec!["adb", "shell", "input", "text", "hi%sthere"]);
    }

    #[test]
    fn type_text_issues_input_text() {
        let mut got: Vec<Vec<String>> = Vec::new();
        let mut run = |args: &[String]| -> Result<(), String> { got.push(args.to_vec()); Ok(()) };
        type_text(&mut run, "user@test.dev").unwrap();
        assert_eq!(got, vec![input_text_argv("user@test.dev")]);
    }
}
