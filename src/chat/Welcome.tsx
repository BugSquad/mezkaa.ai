const STARTERS = ["What's the status?", "What needs me?", "What did the last run finish?"];

export default function Welcome({ tab, onSend }: { tab: "all" | number; onSend(text: string): void }) {
  return (
    <div className="chat-welcome">
      <p>{tab === "all" ? "Ask Mohawer about your projects." : "Ask Mohawer about this project."}</p>
      <div className="chat-welcome-buttons">
        {STARTERS.map((s) => (
          <button key={s} type="button" className="ghost" title="Send this question" onClick={() => onSend(s)}>
            {s}
          </button>
        ))}
      </div>
    </div>
  );
}
