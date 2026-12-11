import { memo } from "react";
import ActionCard from "./ActionCard";
import CopyAnswer from "./CopyAnswer";
import ErrorCard from "./ErrorCard";
import Reply from "./Reply";
import { copyText } from "./blocks";
import { bubbleLabel } from "./cards";
import type { ActionResult, ChatMessage } from "./types";

export type BubbleProps = {
  message: ChatMessage;
  isLast: boolean;
  replying: boolean;
  live?: { status: string; text: string };
  onRetry(): void;
  onUndo(messageId: number, index: number): void;
  onLookUp(messageId: number, index: number): void;
  onOpenStory(action: ActionResult): void;
  onSignIn(): void;
  /** Set on the chat's last note once the idea became a project: the "Open Roadmap" button. */
  roadmapGroup?: number | null;
  onOpenRoadmap?(groupId: number): void;
};

function BubbleView({ message, isLast, replying, live, onRetry, onUndo, onLookUp, onOpenStory, onSignIn, roadmapGroup, onOpenRoadmap }: BubbleProps) {
  if (message.role === "user") {
    return (
      <div className="chat-row chat-row-user">
        <div className="chat-bubble chat-bubble-user">{message.text}</div>
      </div>
    );
  }
  // Mezkaa's own note, by the stored role: plain and centred, no avatar.
  if (message.role === "mezkaa") {
    return (
      <div className="chat-row chat-row-note">
        <div className="chat-note">
          <div>{message.text}</div>
          {roadmapGroup != null && onOpenRoadmap && (
            <button type="button" className="primary" onClick={() => onOpenRoadmap(roadmapGroup)}>Open Roadmap</button>
          )}
        </div>
      </div>
    );
  }
  // A reply still arriving has nothing to copy yet.
  const toCopy = live ? "" : copyText(message.text, message.actions.map((a) => a.line));
  return (
    <div className="chat-row chat-row-mohawer">
      <div className="chat-mohawer">
        <div className="chat-bubble chat-bubble-mohawer">
          <div className="chat-bubble-label">{bubbleLabel(message)}</div>
          {live ? (
            live.text === "" ? (
              <div className="chat-status">
                <span className="chat-spinner" aria-hidden="true" />
                {live.status || "Thinking…"}
              </div>
            ) : (
              <Reply text={live.text} streaming />
            )
          ) : (
            message.text !== "" && <Reply text={message.text} streaming={false} />
          )}
          {!live && message.state === "stopped" && <span className="chat-stopped">Stopped</span>}
          {!live && message.state === "failed" && message.error && (
            <ErrorCard error={message.error} isLast={isLast && !replying} onRetry={onRetry} onSignIn={onSignIn} />
          )}
          {!live &&
            message.actions.map((a, i) => (
              <ActionCard key={i} action={a} onUndo={() => onUndo(message.id, i)} onOpen={() => onOpenStory(a)} onLookUp={() => onLookUp(message.id, i)} />
            ))}
        </div>
        {toCopy !== "" && <CopyAnswer text={toCopy} />}
      </div>
    </div>
  );
}

const Bubble = memo(BubbleView);
export default Bubble;
