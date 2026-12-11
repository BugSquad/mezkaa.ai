import { activityView, type ActivityKind } from "./activity";

// The strip's activity icon (I6): one 18×14 inline SVG per activity, drawn in
// `currentColor`, animated by the `.act-*` keyframes in App.css. Each shape's
// resting style is its animation's first frame, which is what a reduced-motion
// setting shows. Nothing is rendered when there is no activity.

function Shapes({ kind }: { kind: ActivityKind }) {
  switch (kind) {
    case "planning":
      // A folded map, a dashed route drawing itself, a pin dropping at its end.
      return (
        <>
          <path className="act-line" d="M1 3 6 1.5 12 3 17 1.5V11L12 12.5 6 11 1 12.5Z" />
          <path className="act-faint" d="M6 1.5V11M12 3v9.5" />
          <path className="act-route act-d1" d="M2.8 10.2 5 9" />
          <path className="act-route act-d2" d="M6.8 8.2 9.2 8.6" />
          <path className="act-route act-d3" d="M11 8.6 12.8 7.9" />
          <path className="act-mark act-pin" d="M14.2 8.4C13 6.8 12.6 6 12.6 5.2a1.6 1.6 0 0 1 3.2 0c0 .8-.4 1.6-1.6 3.2Z" />
        </>
      );
    case "coding":
      // A `< >` line whose characters appear one by one behind a caret.
      return (
        <>
          <path className="act-line" d="M4 3.5 1.5 7 4 10.5M14 3.5 16.5 7 14 10.5" />
          <rect className="act-char act-c1" x="5.5" y="5.25" width="1.3" height="3.5" rx="0.3" />
          <rect className="act-char act-c2" x="7.6" y="5.25" width="1.3" height="3.5" rx="0.3" />
          <rect className="act-char act-c3" x="9.7" y="5.25" width="1.3" height="3.5" rx="0.3" />
          <path className="act-caret" d="M11.6 4v6" />
        </>
      );
    case "reviewing":
      // A document with lines, glasses sliding along them.
      return (
        <>
          <rect className="act-line" x="3" y="0.75" width="10" height="12.5" rx="1.2" />
          <path className="act-faint" d="M5 4h6M5 6.5h6M5 9h6M5 11.5h4" />
          <g transform="translate(5.3 4.8)">
            <g className="act-glasses">
              <circle className="act-lens" cx="0" cy="0" r="1.9" />
              <circle className="act-lens" cx="4.4" cy="0" r="1.9" />
              <path className="act-line" d="M1.9 0Q2.2-.7 2.5 0" />
            </g>
          </g>
        </>
      );
    case "working":
      // Three dots pulsing in turn.
      return (
        <>
          <circle className="act-dot act-p1" cx="4" cy="7" r="1.6" />
          <circle className="act-dot act-p2" cx="9" cy="7" r="1.6" />
          <circle className="act-dot act-p3" cx="14" cy="7" r="1.6" />
        </>
      );
  }
}

export default function ActivityIcon({ activity }: { activity: string | null | undefined }) {
  const view = activityView(activity);
  if (!view) return null;
  return (
    <span className={`act act-${view.kind}`} role="img" aria-label={view.label} title={view.label}>
      <svg width="18" height="14" viewBox="0 0 18 14" aria-hidden="true" focusable="false">
        <Shapes kind={view.kind} />
      </svg>
    </span>
  );
}
