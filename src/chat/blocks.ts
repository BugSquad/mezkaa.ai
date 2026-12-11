// Splits a Mohawer reply into renderable blocks: markdown, chart and mermaid fences, and a
// placeholder for a mezkaa-action fence, which the user never sees. A mezkaa-idea fence (idea
// mode's stops report) is hidden whole, streaming or not, with no placeholder. Fence rules follow the
// Rust parse_reply: only top-level fences count. Also the gate that keeps a diagram which
// could load something from outside the app from being drawn.

export type Block =
  | { kind: "markdown"; text: string }
  | { kind: "chart" | "mermaid"; source: string; done: boolean }
  | { kind: "pending-action" };

const OPENERS = ["chart", "mermaid", "mezkaa-action", "mezkaa-idea"];

// CommonMark fences: up to three leading spaces, then three or more of one fence character
// (backtick or tilde). A line indented four or more spaces, or by a tab, never opens or closes one.
// Whitespace is ASCII only (spaces and tabs), never String.trim() or \s, to agree with the Rust parser.
// [^] matches any character, so U+2028 and U+2029 are just part of an info string.
const OPEN_RE = /^ {0,3}(`{3,}|~{3,})([^]*)$/;
const trimAscii = (s: string) => s.replace(/^[ \t]+|[ \t]+$/g, "");

function opening(line: string): { char: string; ticks: number; info: string } | null {
  const m = OPEN_RE.exec(line);
  if (!m) return null;
  // A backtick fence's info string cannot hold a backtick; a tilde fence's can.
  if (m[1][0] === "`" && m[2].includes("`")) return null;
  return { char: m[1][0], ticks: m[1].length, info: trimAscii(m[2]) };
}

function closes(line: string, char: string, ticks: number): boolean {
  const m = /^ {0,3}(`+|~+)[ \t]*$/.exec(line);
  return m !== null && m[1][0] === char && m[1].length >= ticks;
}

export function splitReply(text: string, streaming: boolean): Block[] {
  const lines = text.split("\n").map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
  const blocks: Block[] = [];
  let md: string[] = [];
  const flush = () => {
    const t = md.join("\n");
    if (t.trim() !== "") blocks.push({ kind: "markdown", text: t });
    md = [];
  };

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const last = i === lines.length - 1;
    const open = opening(line);
    if (!open) {
      md.push(line);
      i++;
      continue;
    }
    // Half-typed opening line at the very end of a streaming reply: hold it back.
    if (streaming && last) {
      const m = OPEN_RE.exec(line);
      if (m && OPENERS.some((o) => o.startsWith(trimAscii(m[2])))) break;
    }
    // Collect the body up to the closing line.
    let j = i + 1;
    while (j < lines.length && !closes(lines[j], open.char, open.ticks)) j++;
    const closed = j < lines.length;
    const body = lines.slice(i + 1, j);
    const word = open.info;

    if (word === "chart" || word === "mermaid") {
      flush();
      blocks.push({ kind: word, source: body.join("\n"), done: closed || !streaming });
    } else if (word === "mezkaa-action") {
      if (streaming) {
        flush();
        blocks.push({ kind: "pending-action" });
        return blocks;
      }
      if (!closed) break;
    } else if (word === "mezkaa-idea") {
      // Never shown: while streaming an unclosed one hides everything after its opening line.
      if (!closed) break;
    } else {
      md.push(line, ...body);
      if (closed) md.push(lines[j]);
    }
    i = closed ? j + 1 : lines.length;
  }
  flush();
  return blocks;
}

const trimBlankLines = (s: string) => s.replace(/^(?:[ \t]*\n)+|(?:\n[ \t]*)+$/g, "");

// What the Copy button under a reply puts on the clipboard: the reply as Mohawer wrote it
// (Markdown, so lists, code and tables survive a paste), without the action requests the user
// never sees, a chart or diagram as its fenced source, then one line per action card.
export function copyText(text: string, actionLines: string[]): string {
  const parts: string[] = [];
  for (const b of splitReply(text, false)) {
    if (b.kind === "markdown") parts.push(trimBlankLines(b.text));
    else if (b.kind === "chart" || b.kind === "mermaid") parts.push("```" + b.kind + "\n" + b.source + "\n```");
  }
  const lines = actionLines.filter((l) => l.trim() !== "");
  if (lines.length > 0) parts.push(lines.join("\n"));
  return parts.join("\n\n");
}

// A web address (any scheme Mezkaa's webview can fetch over), a protocol-relative one, a CSS
// escape that could spell one, and CSS that loads (url(), image-set(), @import).
const REACHES_OUT = /(?:https?|ftps?|wss?):|\/\/|\\|url\(|image-set\(|@import/i;
// An HTML entity, which could spell one too. Checked before whitespace is dropped.
const ENTITY = /&#|&[a-z][a-z0-9]*;/i;

// A plain `style` / `classDef` line: no directive, comment, quote, tag or bracket on it.
const PLAIN_STYLE_LINE = /^[ \t]*(?:style|classDef)[ \t][^%"'`<>[\]{}()]*$/;

// Mermaid's own entity codes (`#58;`, `#colon;`), as its `encodeEntities` (mermaid 12.3.0)
// finds them: it first drops the last `;` of a `style` or `classDef` line, then takes every
// `#\w+;`, and after drawing writes each one into the SVG as an HTML entity (`&#58;`), which
// its final sanitise decodes. Same patterns, same order. The two trims touch plain style
// lines only, so a trim on a line Mermaid reads differently cannot hide a code it finds.
function hasMermaidEntity(source: string): boolean {
  const trimmed = source
    .split("\n")
    .map((line) =>
      PLAIN_STYLE_LINE.test(line)
        ? line.replace(/style.*:\S*#.*;/g, (m) => m.slice(0, -1)).replace(/classDef.*:\S*#.*;/g, (m) => m.slice(0, -1))
        : line,
    )
    .join("\n");
  return /#\w+;/.test(trimmed);
}

// Mermaid 12.3.0's preprocessing before it parses (`preprocessDiagram`): `cleanupText`'s line
// endings and attribute quotes, then `removeDirectives` (`directiveRegex`, unanchored: a
// `%%{wrap}%%` anywhere vanishes and joins its neighbours), then `cleanupComments`. The patterns
// are the dist's. Front matter is not stripped here; its text is in the raw source, checked too.
const DIRECTIVE = /%{2}{\s*(?:(\w+)\s*:|(\w+))\s*(?:(\w+)|((?:(?!}%{2}).|\r?\n)*))?\s*(?:}%{2})?/gi;
const COMMENT_LINE = /^\s*%%(?!{)[^\n]+\n?/gm;

/** The texts to check: the source as given, the text with directives removed (Mermaid parses
 *  it when a diagram keeps comments) and the text with comments removed too. */
function mermaidTexts(source: string): string[] {
  const cleaned = source
    .replace(/\r\n?/g, "\n")
    .replace(/<(\w+)([^>]*)>/g, (_m, tag: string, attrs: string) => "<" + tag + attrs.replace(/="([^"]*)"/g, "='$1'") + ">");
  const withComments = cleaned.replace(DIRECTIVE, "");
  return [source, withComments, withComments.replace(COMMENT_LINE, "").trimStart()];
}

function textReachesOut(text: string): boolean {
  return ENTITY.test(text) || hasMermaidEntity(text) || REACHES_OUT.test(text.replace(/\s+/g, ""));
}

/** Whether drawing this Mermaid source could fetch something from outside the app. Mermaid's
 *  strict mode still loads an image shape's `img` (while rendering), an `<img>` in an HTML label
 *  and CSS from `classDef`, `style` or a `themeCSS` directive, so such a diagram is not drawn.
 *  An address can also be spelt with HTML entities or with Mermaid's own entity codes
 *  (`https#58;#47;#47;host`, which Mermaid turns into `&#58;` after its own checks), or split by
 *  a directive or comment Mermaid removes before parsing, so every check runs on the source as
 *  given and on what Mermaid parses. Entities are looked for in each text as it is; for the
 *  rest, whitespace is dropped first, as a URL parser ignores tabs and newlines inside an address.
 *
 *  This is the second layer. The guarantee is the content security policy in `index.html`,
 *  which stops the webview loading any remote image, font or media whatever a diagram holds. */
export function diagramReachesOut(source: string): boolean {
  return mermaidTexts(source).some(textReachesOut);
}
