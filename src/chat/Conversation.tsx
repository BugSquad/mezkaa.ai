import { useEffect, useLayoutEffect, useRef, useState } from "react";
import Bubble from "./Bubble";
import type { Live } from "./store";
import type { ActionResult, ChatMessage } from "./types";

const lastUserId = (ms: ChatMessage[]): number | null => {
  for (let i = ms.length - 1; i >= 0; i--) if (ms[i].role === "user") return ms[i].id;
  return null;
};

const lastNoteId = (ms: ChatMessage[]): number | null => {
  for (let i = ms.length - 1; i >= 0; i--) if (ms[i].role === "mezkaa") return ms[i].id;
  return null;
};

export default function Conversation({
  chatId,
  messages,
  live,
  replying,
  onRetry,
  onUndo,
  onLookUp,
  onOpenStory,
  onSignIn,
  createdGroup,
  onOpenRoadmap,
}: {
  chatId: number;
  messages: ChatMessage[];
  live: Live | undefined;
  replying: boolean;
  onRetry(): void;
  onUndo(messageId: number, index: number): void;
  onLookUp(messageId: number, index: number): void;
  onOpenStory(action: ActionResult): void;
  onSignIn(): void;
  createdGroup: number | null;
  onOpenRoadmap(groupId: number): void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const near = useRef(true);
  const [away, setAway] = useState(false);

  const noteId = lastNoteId(messages);
  const toBottom = () => {
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
    near.current = true;
    setAway(false);
  };

  useLayoutEffect(() => {
    toBottom();
  }, [chatId]);

  const lastUser = useRef<number | null>(null);
  useLayoutEffect(() => {
    lastUser.current = lastUserId(messages);
  }, [chatId]);

  useEffect(() => {
    const u = lastUserId(messages);
    const sentNew = u !== null && lastUser.current !== null && u !== lastUser.current;
    lastUser.current = u;
    if (sentNew) {
      toBottom();
      return;
    }
    if (near.current) {
      const el = ref.current;
      if (el) el.scrollTop = el.scrollHeight;
    } else {
      setAway(true);
    }
  }, [messages, live?.text, live?.status]);

  const onScroll = () => {
    const el = ref.current;
    if (!el) return;
    near.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 80;
    if (near.current) setAway(false);
  };

  return (
    <div className="chat-convo-wrap">
      <div className="chat-convo" ref={ref} onScroll={onScroll}>
        {messages.map((m, i) => (
          <Bubble
            key={m.id}
            message={m}
            isLast={i === messages.length - 1}
            replying={replying}
            live={live && live.messageId === m.id ? live : undefined}
            onRetry={onRetry}
            onUndo={onUndo}
            onLookUp={onLookUp}
            onOpenStory={onOpenStory}
            onSignIn={onSignIn}
            roadmapGroup={m.id === noteId ? createdGroup : null}
            onOpenRoadmap={onOpenRoadmap}
          />
        ))}
      </div>
      {away && (
        <button type="button" className="ghost chat-jump" title="Jump to the newest message" onClick={toBottom}>
          ↓ New
        </button>
      )}
    </div>
  );
}
