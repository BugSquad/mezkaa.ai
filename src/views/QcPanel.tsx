import type { QcVerdict, QcEvent } from "../types";

interface Props {
  phases: QcEvent[];
  verdict: QcVerdict | null;
  screenshotUrl?: string; // convertFileSrc(screenshot_png) — optional, wired later
}

// Map each streamed phase to an approximate completion percent + a human label.
const PHASE_PCT: Record<string, number> = {
  design: 15, launch: 35, flow: 45, settle: 55, capture: 70, review: 88,
  done: 100, result: 100, error: 100,
};
const PHASE_LABEL: Record<string, string> = {
  design: "Fetching design spec",
  launch: "Building & launching app",
  flow: "Running navigation flow",
  settle: "Waiting for screen to settle",
  capture: "Capturing screenshot",
  review: "Reviewing render vs design",
  done: "Done",
  result: "Done",
  error: "Failed",
};

export default function QcPanel({ phases, verdict, screenshotUrl }: Props) {
  const last = phases.length > 0 ? phases[phases.length - 1] : null;
  const isError = last?.phase === "error";
  const running =
    !!last && !verdict && !isError && last.phase !== "done" && last.phase !== "result";
  const pct = last ? PHASE_PCT[last.phase] ?? 0 : 0;
  const label = last
    ? running
      ? `${PHASE_LABEL[last.phase] ?? last.phase}…`
      : isError
        ? "Failed"
        : "Done"
    : "";

  return (
    <div className="qc-panel">
      {last && (
        <div className="qc-progress">
          <div className={`qc-progress-bar${running ? " running" : ""}${isError ? " error" : ""}`}>
            <div className="qc-progress-fill" style={{ width: `${pct}%` }} />
          </div>
          <div className="qc-progress-label">{label}</div>
        </div>
      )}
      {phases.length > 0 && (
        <div className="qc-phases">
          {phases.map((p, i) => (
            <div key={i} className={`qc-phase qc-phase-${p.phase}`}>
              <b>{p.phase}</b> — {p.message}
            </div>
          ))}
        </div>
      )}
      <div className="qc-compare">
        {screenshotUrl && <img className="qc-shot" src={screenshotUrl} alt="rendered screen" />}
        {verdict && (
          <div className={`qc-verdict ${verdict.pass ? "pass" : "fail"}`}>
            <div className="qc-score">{verdict.pass ? "PASS" : "FAIL"} · {verdict.score}%</div>
            {verdict.notes && <div className="qc-notes">{verdict.notes}</div>}
            {verdict.findings.length > 0 && (
              <ul className="qc-findings">
                {verdict.findings.map((f, i) => (
                  <li key={i}>
                    <b>[{f.severity}] {f.area}</b>: expected <code>{f.expected}</code>, saw <code>{f.actual}</code>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
