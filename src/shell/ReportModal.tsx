import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { renderMarkdown } from "./markdown";

interface Props {
  groupId: number;
  /** The incident or run report's path, as a notice, a timeline row or a PR card gives it. */
  path: string;
  onClose: () => void;
}

// One report (an incident or a run summary), read with `read_report` and shown
// as Markdown. Used by Notifications, Timeline and Pull requests.
export default function ReportModal({ groupId, path, onClose }: Props) {
  const [report, setReport] = useState<{ text: string | null; error: string | null }>({ text: null, error: null });
  useEffect(() => {
    let cancelled = false;
    setReport({ text: null, error: null });
    invoke<string>("read_report", { groupId, path })
      .then((text) => { if (!cancelled) setReport({ text, error: null }); })
      .catch((e) => { if (!cancelled) setReport({ text: null, error: String(e) }); });
    return () => { cancelled = true; };
  }, [groupId, path]);
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" style={{ width: "min(760px, 92vw)" }} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <h2>Report</h2>
          <button className="ghost" onClick={onClose}>Close</button>
        </div>
        <div className="modal-body sd-markdown">
          {report.error ? <div className="alert">{report.error}</div>
            : report.text == null ? <span className="muted">Loading…</span>
            : renderMarkdown(report.text)}
        </div>
      </div>
    </div>
  );
}
