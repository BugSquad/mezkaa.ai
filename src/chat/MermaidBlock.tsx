import { memo, useEffect, useState, type MouseEvent } from "react";
import { diagramReachesOut } from "./blocks";

let initialised = false;
let counter = 0;

type Result = { source: string; svg: string } | { source: string; error: true };

// Mermaid's own secure keys, plus the ones that carry CSS or the label sanitiser's
// rules, so a diagram's init directive cannot set them.
const SECURE = [
  "secure", "securityLevel", "startOnLoad", "maxTextSize", "suppressErrorRendering", "maxEdges",
  "themeCSS", "themeVariables", "fontFamily", "altFontFamily", "dompurifyConfig",
];

// The label sanitiser's rules (mermaid 12.3.0 `sanitizeText` uses these in place of its
// default `{ FORBID_TAGS: ["style"] }`, so "style" stays): no image tags in a label. Labels
// only; Mermaid's final SVG sanitise has fixed rules of its own. The content security policy
// in index.html is the guarantee; this and the gate (diagramReachesOut) are layers above it.
const LABEL_PURIFY = { FORBID_TAGS: ["style", "img", "image"] };

// A link in a drawn diagram must not navigate the webview.
const noLinks = (e: MouseEvent) => {
  if ((e.target as Element).closest("a")) e.preventDefault();
};

function MermaidBlock({ source, done }: { source: string; done: boolean }) {
  const [result, setResult] = useState<Result | null>(null);
  // Could load something from outside the app while drawn (see diagramReachesOut): not drawn.
  const refused = done && diagramReachesOut(source);

  useEffect(() => {
    if (!done || refused) return;
    let stale = false;
    const id = `mermaid-diagram-${++counter}`;
    (async () => {
      try {
        const mermaid = (await import("mermaid")).default;
        if (!initialised) {
          mermaid.initialize({ startOnLoad: false, securityLevel: "strict", theme: "dark", secure: SECURE, dompurifyConfig: LABEL_PURIFY });
          initialised = true;
        }
        const { svg } = await mermaid.render(id, source);
        if (!stale) setResult({ source, svg });
      } catch {
        // mermaid can leave its temporary error node in the page body; remove this render's own.
        document.getElementById(`d${id}`)?.remove();
        if (!stale) setResult({ source, error: true });
      }
    })();
    return () => {
      stale = true;
    };
  }, [source, done, refused]);

  if (!done) return <p className="chat-quiet">Drawing diagram…</p>;
  if (refused) {
    return (
      <div className="chat-error-card">
        <strong>Mezkaa does not draw this diagram</strong>
        <p>It refers to an address outside the app.</p>
        <details>
          <summary>Source</summary>
          <pre>{source}</pre>
        </details>
      </div>
    );
  }
  if (!result || result.source !== source) return <p className="chat-quiet">Drawing diagram…</p>;
  if ("error" in result) {
    return (
      <div className="chat-error-card">
        <strong>Could not draw this diagram</strong>
        <details>
          <summary>Source</summary>
          <pre>{source}</pre>
        </details>
      </div>
    );
  }
  return <div className="chat-diagram" onClick={noLinks} onAuxClick={noLinks} dangerouslySetInnerHTML={{ __html: result.svg }} />;
}

export default memo(MermaidBlock);
