import { STOPS, fillPercent, prefill, settledCount, stopLook, type IdeaState } from "./idea";

// The track of stops under idea mode's chat head. An open stop is a button: it
// puts "Let's talk about …" in the composer; nothing is sent.
export default function IdeaTrack({ title, state, onPick }: { title: string; state: IdeaState; onPick(text: string): void }) {
  const fill = fillPercent(state);
  return (
    <div className="idea">
      <div className="idea-head">
        <span className="idea-name">{title}</span>
        <span className="idea-pill">Idea mode</span>
        <span className="idea-count"><b>{settledCount(state)}</b> of {STOPS.length}</span>
      </div>
      <div className="idea-track">
        <div className="idea-stops">
          <div className="idea-fill" style={{ width: `calc((100% - 14px) * ${fill / 100})` }} />
          {STOPS.map((s) => {
            const look = stopLook(state, s.key);
            const body = (
              <>
                <span className="idea-dot" />
                <span className="idea-lab">{s.label}</span>
              </>
            );
            return look === "open" ? (
              <button key={s.key} type="button" className="idea-stop idea-open" title={`Talk about ${s.label.toLowerCase()}`} onClick={() => onPick(prefill(s.label))}>
                {body}
              </button>
            ) : (
              <div key={s.key} className={`idea-stop idea-${look}`}>{body}</div>
            );
          })}
        </div>
      </div>
      <div className="idea-legend">
        <span className="idea-l1">settled</span>
        <span className="idea-l2">Mohawer's call, you agreed</span>
        <span className="idea-l4">being discussed</span>
        <span className="idea-l3">still open</span>
      </div>
    </div>
  );
}
