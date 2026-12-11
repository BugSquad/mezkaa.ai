import { engineName } from "./runScreen";

interface Props {
  engines: string[];
  onPick: (engine: string) => void;
  onClose: () => void;
}

export default function EnginePicker({ engines, onPick, onClose }: Props) {
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head" style={{ display: "flex", justifyContent: "space-between" }}>
          <h2>New Agent</h2>
          <button className="ghost" onClick={onClose}>Close</button>
        </div>
        <div className="modal-body">
          {engines.length === 0 ? (
            <div className="stub">No engines detected on PATH (Claude, Codex or Antigravity).</div>
          ) : (
            <div className="field-row">
              {engines.map((e) => (
                <button key={e} className="primary" onClick={() => onPick(e)}>{engineName(e)}</button>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
