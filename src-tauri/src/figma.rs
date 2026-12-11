//! DesignSource: fetch a frame's exact design tokens from the Figma REST API and
//! distill them into a compact `DesignSpec` the VisualReviewer is held to.
//! Rust is not an MCP client, so the Conductor calls Figma REST directly.

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct DesignEl {
    pub name: String,
    pub kind: String,
    pub fill: Option<String>,
    pub corner_radius: Option<f64>,
    pub padding: Option<[f64; 4]>, // top, right, bottom, left
    pub text: Option<String>,
    pub font: Option<String>,
    pub font_size: Option<f64>,
    pub font_weight: Option<f64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct DesignSpec {
    pub frame: String,
    pub width: f64,
    pub height: f64,
    pub elements: Vec<DesignEl>,
}

/// Extract the file key from a Figma file/design URL: the path segment after
/// `/file/` or `/design/`.
pub fn figma_file_key(url: &str) -> Result<String, String> {
    for marker in ["/design/", "/file/"] {
        if let Some(i) = url.find(marker) {
            let rest = &url[i + marker.len()..];
            let key = rest.split(['/', '?']).next().unwrap_or("");
            if !key.is_empty() {
                return Ok(key.to_string());
            }
        }
    }
    Err(format!("no Figma file key in URL: {url}"))
}

/// Extract the node id from a URL's `node-id` query param and normalize Figma's
/// `1-2` (and `%3A`-escaped `10:44`) to the REST API's `1:2` form.
pub fn figma_node_id(url: &str) -> Result<String, String> {
    let q = url.split("node-id=").nth(1).ok_or_else(|| format!("no node-id in URL: {url}"))?;
    let raw = q.split('&').next().unwrap_or("");
    let decoded = raw.replace("%3A", ":").replace("%3a", ":");
    let id = decoded.replace('-', ":");
    if id.is_empty() {
        return Err(format!("empty node-id in URL: {url}"));
    }
    Ok(id)
}

fn hex_from_fills(node: &serde_json::Value) -> Option<String> {
    let c = node.get("fills")?.as_array()?.iter()
        .find(|f| f.get("type").and_then(|t| t.as_str()) == Some("SOLID"))?
        .get("color")?;
    let to255 = |k: &str| -> Option<i64> { Some((c.get(k)?.as_f64()? * 255.0).round() as i64) };
    Some(format!("#{:02X}{:02X}{:02X}", to255("r")?, to255("g")?, to255("b")?))
}

fn f64_at(node: &serde_json::Value, key: &str) -> Option<f64> {
    node.get(key).and_then(|v| v.as_f64())
}

fn distill_el(node: &serde_json::Value, out: &mut Vec<DesignEl>) {
    let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let kind = node.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let padding = match (f64_at(node, "paddingTop"), f64_at(node, "paddingRight"),
                         f64_at(node, "paddingBottom"), f64_at(node, "paddingLeft")) {
        (Some(t), Some(r), Some(b), Some(l)) => Some([t, r, b, l]),
        _ => None,
    };
    let style = node.get("style");
    out.push(DesignEl {
        name,
        kind,
        fill: hex_from_fills(node),
        corner_radius: f64_at(node, "cornerRadius"),
        padding,
        text: node.get("characters").and_then(|v| v.as_str()).map(String::from),
        font: style.and_then(|s| s.get("fontFamily")).and_then(|v| v.as_str()).map(String::from),
        font_size: style.and_then(|s| f64_at(s, "fontSize")),
        font_weight: style.and_then(|s| f64_at(s, "fontWeight")),
    });
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for child in children {
            distill_el(child, out);
        }
    }
}

/// Flatten a Figma node tree into a compact list of elements with their exact
/// tokens. The root frame itself is not emitted as an element (only its size).
pub fn distill_design_spec(frame_name: &str, node_json: &serde_json::Value) -> DesignSpec {
    let bbox = node_json.get("absoluteBoundingBox");
    let width = bbox.and_then(|b| f64_at(b, "width")).unwrap_or(0.0);
    let height = bbox.and_then(|b| f64_at(b, "height")).unwrap_or(0.0);
    let mut elements = Vec::new();
    if let Some(children) = node_json.get("children").and_then(|c| c.as_array()) {
        for child in children {
            distill_el(child, &mut elements);
        }
    }
    DesignSpec { frame: frame_name.to_string(), width, height, elements }
}

/// GET https://api.figma.com/v1/files/{file_key}/nodes?ids={node_id} with the
/// user's Figma token, then distill the node's document tree into a DesignSpec.
pub fn fetch_design_spec(file_key: &str, node_id: &str, token: &str, frame_name: &str)
    -> Result<DesignSpec, String>
{
    let url = format!("https://api.figma.com/v1/files/{file_key}/nodes?ids={node_id}");
    let resp = match ureq::get(&url).set("X-Figma-Token", token).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(403, _)) => return Err("Figma rejected the token (403)".into()),
        Err(ureq::Error::Status(404, _)) => return Err(format!("Figma file/node not found: {file_key} / {node_id}")),
        Err(ureq::Error::Status(code, _)) => return Err(format!("Figma API error (HTTP {code})")),
        Err(ureq::Error::Transport(t)) => return Err(format!("network error reaching Figma: {}", t.kind())),
    };
    let body: serde_json::Value = resp.into_json().map_err(|e| format!("Figma response parse error: {e}"))?;
    let doc = body.get("nodes")
        .and_then(|n| n.get(node_id))
        .and_then(|n| n.get("document"))
        .ok_or_else(|| format!("Figma response missing node {node_id}"))?;
    Ok(distill_design_spec(frame_name, doc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_key_from_url() {
        assert_eq!(
            figma_file_key("https://www.figma.com/design/abc123XYZ/Lumen?node-id=1-2").unwrap(),
            "abc123XYZ"
        );
        assert_eq!(
            figma_file_key("https://www.figma.com/file/KEY99/Foo").unwrap(),
            "KEY99"
        );
        assert!(figma_file_key("https://example.com/nope").is_err());
    }

    #[test]
    fn node_id_from_url_normalizes_dash_to_colon() {
        // Figma URLs use `1-2`; the REST API expects `1:2`.
        assert_eq!(figma_node_id("https://figma.com/design/K/N?node-id=1-2").unwrap(), "1:2");
        assert_eq!(figma_node_id("https://figma.com/design/K/N?node-id=10%3A44").unwrap(), "10:44");
        assert!(figma_node_id("https://figma.com/design/K/N").is_err());
    }

    fn sample_node() -> serde_json::Value {
        serde_json::json!({
            "name": "Destinations / List",
            "absoluteBoundingBox": { "width": 360.0, "height": 800.0 },
            "children": [{
                "name": "SaveButton",
                "type": "FRAME",
                "cornerRadius": 8.0,
                "paddingTop": 12.0, "paddingRight": 16.0, "paddingBottom": 12.0, "paddingLeft": 16.0,
                "fills": [{ "type": "SOLID", "color": { "r": 0.102, "g": 0.451, "b": 0.910, "a": 1.0 } }],
                "children": [{
                    "name": "Label",
                    "type": "TEXT",
                    "characters": "Save",
                    "style": { "fontFamily": "Inter", "fontSize": 16.0, "fontWeight": 600.0 }
                }]
            }]
        })
    }

    #[test]
    fn distill_extracts_tokens() {
        let spec = distill_design_spec("Destinations / List", &sample_node());
        assert_eq!(spec.frame, "Destinations / List");
        assert_eq!(spec.width, 360.0);
        let btn = spec.elements.iter().find(|e| e.name == "SaveButton").unwrap();
        assert_eq!(btn.fill.as_deref(), Some("#1A73E8"));
        assert_eq!(btn.corner_radius, Some(8.0));
        assert_eq!(btn.padding, Some([12.0, 16.0, 12.0, 16.0]));
        let label = spec.elements.iter().find(|e| e.name == "Label").unwrap();
        assert_eq!(label.text.as_deref(), Some("Save"));
        assert_eq!(label.font.as_deref(), Some("Inter"));
        assert_eq!(label.font_size, Some(16.0));
        assert_eq!(label.font_weight, Some(600.0));
    }
}
