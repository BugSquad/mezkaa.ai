import { type ReactNode, useEffect, useLayoutEffect, useRef } from "react";
import { canSend, overLimit, sendKey } from "./composer";

export default function Composer({
  chatKey,
  draft,
  replying,
  onDraft,
  onSend,
  onStop,
  above,
}: {
  chatKey: number | null;
  draft: string;
  replying: boolean;
  onDraft(text: string): void;
  onSend(text: string): void;
  onStop(): void;
  /** A row inside the composer panel, above the text field (the `$project` shortcuts). */
  above?: ReactNode;
}) {
  const ref = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    ref.current?.focus();
  }, [chatKey]);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 120)}px`;
  }, [draft]);

  const send = () => {
    if (canSend(draft, replying)) onSend(draft);
  };
  const over = overLimit(draft);

  return (
    <div className="chat-composer">
      {above}
      <div className="chat-composer-box">
        <textarea
          ref={ref}
          rows={1}
          value={draft}
          placeholder="Message Mohawer…"
          onChange={(e) => onDraft(e.target.value)}
          onKeyDown={(e) => {
            const k = sendKey({ key: e.key, shiftKey: e.shiftKey, isComposing: e.nativeEvent.isComposing });
            if (k === "send") {
              e.preventDefault();
              send();
            }
          }}
        />
        {replying ? (
          <button type="button" className="ghost" title="Stop the reply" onClick={onStop}>
            Stop
          </button>
        ) : (
          <button type="button" className="primary" title="Send (Enter)" disabled={!canSend(draft, replying)} onClick={send}>
            Send
          </button>
        )}
      </div>
      {over && <div className="chat-composer-over">{over}</div>}
    </div>
  );
}
