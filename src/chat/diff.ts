// A line diff of two ticket texts, grouped by the section each change falls in.
export type DiffLine = { op: "same" | "del" | "add"; text: string };
export type Hunk = { label: string; lines: DiffLine[] };

function split(text: string): string[] {
  const parts = text.split("\n").map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
  // A final newline ends the last line; it does not start an empty one.
  if (parts.length > 1 && parts[parts.length - 1] === "") parts.pop();
  return parts;
}

export function diffLines(before: string, after: string): DiffLine[] {
  const full = split(before);
  const fullB = split(after);
  // The lines both texts start and end with are the same; only the middle needs the table.
  let head = 0;
  while (head < full.length && head < fullB.length && full[head] === fullB[head]) head++;
  let tail = 0;
  while (
    tail < full.length - head &&
    tail < fullB.length - head &&
    full[full.length - 1 - tail] === fullB[fullB.length - 1 - tail]
  )
    tail++;
  const a = full.slice(head, full.length - tail);
  const b = fullB.slice(head, fullB.length - tail);
  const n = a.length;
  const m = b.length;
  // lcs[i][j]: length of the common run of a[i..] and b[j..].
  const lcs: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    }
  }
  const out: DiffLine[] = full.slice(0, head).map((text) => ({ op: "same" as const, text }));
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      out.push({ op: "same", text: a[i] });
      i++;
      j++;
    } else if (lcs[i + 1][j] >= lcs[i][j + 1]) {
      out.push({ op: "del", text: a[i++] });
    } else {
      out.push({ op: "add", text: b[j++] });
    }
  }
  while (i < n) out.push({ op: "del", text: a[i++] });
  while (j < m) out.push({ op: "add", text: b[j++] });
  for (const text of full.slice(full.length - tail)) out.push({ op: "same", text });
  return out;
}

// Follows one text line by line and names the section each line is in.
class Section {
  private index = 0;
  private front = false;
  private label = "Top";
  next(line: string): string {
    const first = this.index++ === 0;
    if (first && line === "---") {
      this.front = true;
      return "Title";
    }
    if (this.front) {
      if (line === "---") this.front = false;
      return "Title";
    }
    if (line.startsWith("## ")) this.label = line.slice(3).trim();
    return this.label;
  }
}

export function changeHunks(before: string, after: string): Hunk[] {
  const old = new Section();
  const now = new Section();
  const hunks: Hunk[] = [];
  for (const line of diffLines(before, after)) {
    if (line.op === "same") {
      old.next(line.text);
      now.next(line.text);
      continue;
    }
    const label = (line.op === "del" ? old : now).next(line.text);
    const last = hunks[hunks.length - 1];
    if (last && last.label === label) last.lines.push(line);
    else hunks.push({ label, lines: [line] });
  }
  // A blank line at a hunk's edge is only a separator: drop it, and any hunk it leaves empty.
  const blank = (l: DiffLine) => l.text.trim() === "";
  for (const h of hunks) {
    while (h.lines.length > 0 && blank(h.lines[0])) h.lines.shift();
    while (h.lines.length > 0 && blank(h.lines[h.lines.length - 1])) h.lines.pop();
  }
  return hunks.filter((h) => h.lines.length > 0);
}
