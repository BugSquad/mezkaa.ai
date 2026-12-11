import { useState, type ReactNode } from "react";
import type { DesignLink } from "../types";
import { linksLockText, shortUrl, type LinkRow, type LinksLock } from "./designLinks";

interface Props {
  /** The editable links (what `onSave` replaces). */
  links: DesignLink[];
  /** Every row to show: read-only ones first, then the links. */
  rows: LinkRow[];
  /** No Add and no × when set; only "running" says why (`linksLockText`). */
  lock: LinksLock;
  /** Saves the whole new list: null = saved, otherwise the refusal to show. */
  onSave: (links: DesignLink[]) => Promise<string | null>;
  /** Shown under the rows, before the fields (the old `theme_ref` line). */
  note?: ReactNode;
}

/** The Design section's list of links with ×, and the fields to add one. */
export default function DesignLinksEditor({ links, rows, lock, onSave, note }: Props) {
  const locked = lock !== null;
  const lockText = linksLockText(lock);
  const [url, setUrl] = useState("");
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);

  async function save(next: DesignLink[]): Promise<boolean> {
    setBusy(true);
    setRefusal(null);
    const err = await onSave(next);
    setBusy(false);
    if (err) setRefusal(err);
    return !err;
  }

  async function add() {
    if (!url.trim()) return;
    if (await save([...links, { url: url.trim(), label: label.trim() }])) {
      setUrl("");
      setLabel("");
    }
  }

  let linkIdx = -1;
  return (
    <div className="form-group">
      {rows.length === 0 && <div className="sd-row sd-dim">No design links.</div>}
      {rows.map((r, i) => {
        if (r.editable) linkIdx += 1;
        const idx = linkIdx;
        return (
          <div className="sd-row dl-row" key={i}>
            <span className="dl-text">
              {r.url ? (
                <a className="md-link" href={r.url} target="_blank" rel="noreferrer" title={r.url}>
                  {r.tool}{r.label ? ` · ${r.label}` : ""}
                </a>
              ) : (
                <span>{r.tool}{r.label ? ` · ${r.label}` : ""}</span>
              )}
              {r.url && <span className="sd-dim"> {shortUrl(r.url)}</span>}
            </span>
            {r.editable && !locked && (
              <button
                className="dl-x"
                title="Remove this link"
                aria-label="Remove this link"
                disabled={busy}
                onClick={() => { void save(links.filter((_, k) => k !== idx)); }}
              >×</button>
            )}
          </div>
        );
      })}
      {note}
      {locked ? (
        lockText && <div className="sd-row sd-dim">{lockText}</div>
      ) : (
        <div className="form-field">
          <input
            className="path-input"
            placeholder="Paste a design link…"
            value={url}
            disabled={busy}
            onChange={(e) => setUrl(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter") void add(); }}
          />
          <input
            className="path-input"
            placeholder="Label (optional)"
            value={label}
            disabled={busy}
            onChange={(e) => setLabel(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter") void add(); }}
          />
          <div className="form-actions">
            <button className="primary" disabled={busy || !url.trim()} onClick={() => { void add(); }}>Add</button>
          </div>
        </div>
      )}
      {refusal && <div className="alert">{refusal}</div>}
    </div>
  );
}
