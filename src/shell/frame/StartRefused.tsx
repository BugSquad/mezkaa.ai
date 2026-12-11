import { useState } from "react";
import { startRefusedText } from "./strip";
import "./frame.css";

interface Props {
  errors: string[];
  onDismiss(): void;
}

// The reasons the last ▶ Run or Guided Play refused to start, as one red line
// under the strip on every screen of that project's tab (spec §6.6).
export default function StartRefused({ errors, onDismiss }: Props) {
  const [open, setOpen] = useState(false);
  const t = startRefusedText(errors);
  if (!t) return null;
  return (
    <div className="start-refused" role="alert">
      <div className="start-refused-text">
        {t.first}
        {t.more > 0 && (
          <button type="button" className="start-refused-more" aria-expanded={open} onClick={() => setOpen(!open)}>
            ({t.more} more)
          </button>
        )}
        {open && t.more > 0 && (
          <ul className="start-refused-rest">
            {errors.slice(1).map((e, i) => <li key={i}>{e}</li>)}
          </ul>
        )}
      </div>
      <button type="button" title="Dismiss" aria-label="Dismiss" onClick={onDismiss}>✕</button>
    </div>
  );
}
