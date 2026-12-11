import type { BusyJob } from "../../types";
import { hoverText, isBusy, progressLabel } from "./busy";
import "./frame.css";

/** The app-wide working line: a thin moving line on the status strip's bottom edge. */
export default function BusyLine({ jobs }: { jobs: BusyJob[] }) {
  if (!isBusy(jobs)) return null;
  const count = progressLabel(jobs);
  const shown = jobs.find((j) => j.kind === "tickets" && j.progress !== null)?.progress ?? null;
  return (
    <div className="busy-anchor">
      <div
        className="busy-line"
        role="progressbar"
        aria-label="Mezkaa is working"
        title={hoverText(jobs)}
        {...(shown ? { "aria-valuenow": shown[0], "aria-valuemax": shown[1] } : {})}
      >
        <div className="busy-track">
          <div className="busy-seg" />
        </div>
      </div>
      {count && <div className="busy-count">{count}</div>}
    </div>
  );
}
