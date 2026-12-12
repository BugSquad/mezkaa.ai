import "../shell/frame/frame.css";

/** A small pill at the status strip's right end: a downloaded update is waiting. Opens Settings → General. */
export default function UpdatePill({ onClick }: { onClick: () => void }) {
  return (
    <button className="update-pill" onClick={onClick} title="Open Settings → General to restart">
      Update ready
    </button>
  );
}
