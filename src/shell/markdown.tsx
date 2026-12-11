import type { ReactNode } from "react";

// Only web links become anchors. Reports can quote worker output, so a
// `javascript:`, `file:` or any other scheme renders as plain text.
const SAFE_HREF = /^https?:\/\//i;

// Inline spans: **bold**, `code`, [text](url). Text is passed as React children,
// so it is inherently escaped — no HTML injection, no dangerouslySetInnerHTML.
function renderInline(text: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  const re = /(\*\*([^*]+)\*\*)|(`([^`]+)`)|(\[([^\]]+)\]\(([^)]+)\))/g;
  let last = 0;
  let i = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) nodes.push(text.slice(last, m.index));
    if (m[1]) {
      nodes.push(<strong key={`${keyPrefix}-b${i}`}>{m[2]}</strong>);
    } else if (m[3]) {
      nodes.push(<code key={`${keyPrefix}-c${i}`} className="md-code">{m[4]}</code>);
    } else if (m[5] && !SAFE_HREF.test(m[7].trim())) {
      nodes.push(m[0]);
    } else if (m[5]) {
      nodes.push(
        <a key={`${keyPrefix}-l${i}`} className="md-link" href={m[7].trim()} target="_blank" rel="noreferrer">
          {m[6]}
        </a>
      );
    }
    last = m.index + m[0].length;
    i++;
  }
  if (last < text.length) nodes.push(text.slice(last));
  return nodes;
}

const CHECK = /^[-*]\s+\[([ xX])\]\s+(.*)$/;
const BULLET = /^[-*]\s+(.*)$/;
const ORDERED = /^\d+\.\s+(.*)$/;
const HEADING = /^(#{1,3})\s+(.*)$/;

// Block-level line parser for the story-template markdown subset. Returns a
// React fragment. Any line it does not recognize becomes paragraph text, so
// unusual markdown degrades gracefully instead of breaking.
export function renderMarkdown(md: string): ReactNode {
  const src = (md ?? "").replace(/\r\n/g, "\n").replace(/<!--[\s\S]*?-->/g, "");
  const lines = src.split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;
  let paragraph: string[] = [];

  const flush = () => {
    if (paragraph.length) {
      const k = key++;
      blocks.push(<p key={`p${k}`} className="md-p">{renderInline(paragraph.join(" "), `p${k}`)}</p>);
      paragraph = [];
    }
  };

  while (i < lines.length) {
    const t = lines[i].trim();

    if (t === "") { flush(); i++; continue; }

    const h = HEADING.exec(t);
    if (h) {
      flush();
      const k = key++;
      const content = renderInline(h[2], `h${k}`);
      const level = h[1].length;
      if (level === 1) blocks.push(<h3 key={`h${k}`} className="md-h1">{content}</h3>);
      else if (level === 2) blocks.push(<h4 key={`h${k}`} className="md-h2">{content}</h4>);
      else blocks.push(<h5 key={`h${k}`} className="md-h3">{content}</h5>);
      i++; continue;
    }

    if (CHECK.test(t)) {
      flush();
      const k = key++;
      const items: ReactNode[] = [];
      while (i < lines.length && CHECK.test(lines[i].trim())) {
        const cm = CHECK.exec(lines[i].trim())!;
        const checked = cm[1].toLowerCase() === "x";
        items.push(
          <li key={`ck${k}-${items.length}`} className="md-check">
            <input type="checkbox" checked={checked} disabled readOnly />
            <span>{renderInline(cm[2], `ck${k}-${items.length}`)}</span>
          </li>
        );
        i++;
      }
      blocks.push(<ul key={`ul${k}`} className="md-checklist">{items}</ul>);
      continue;
    }

    if (BULLET.test(t) && !CHECK.test(t)) {
      flush();
      const k = key++;
      const items: ReactNode[] = [];
      while (i < lines.length && BULLET.test(lines[i].trim()) && !CHECK.test(lines[i].trim())) {
        const im = BULLET.exec(lines[i].trim())!;
        items.push(<li key={`li${k}-${items.length}`}>{renderInline(im[1], `li${k}-${items.length}`)}</li>);
        i++;
      }
      blocks.push(<ul key={`ul${k}`} className="md-ul">{items}</ul>);
      continue;
    }

    if (ORDERED.test(t)) {
      flush();
      const k = key++;
      const items: ReactNode[] = [];
      while (i < lines.length && ORDERED.test(lines[i].trim())) {
        const im = ORDERED.exec(lines[i].trim())!;
        items.push(<li key={`oli${k}-${items.length}`}>{renderInline(im[1], `oli${k}-${items.length}`)}</li>);
        i++;
      }
      blocks.push(<ol key={`ol${k}`} className="md-ol">{items}</ol>);
      continue;
    }

    paragraph.push(t);
    i++;
  }
  flush();
  return <>{blocks}</>;
}
