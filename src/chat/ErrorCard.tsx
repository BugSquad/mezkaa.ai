import { errorText } from "./cards";
import type { ChatError } from "./types";

const clock = (secs: number): string => {
  const d = new Date(secs * 1000);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

export default function ErrorCard({ error, isLast, onRetry, onSignIn }: { error: ChatError; isLast: boolean; onRetry(): void; onSignIn(): void }) {
  const setup = error.kind === "not_signed_in" || error.kind === "not_installed";
  return (
    <div className="chat-errcard">
      <div>{errorText(error, clock)}</div>
      <div className="chat-errcard-actions">
        {isLast && (
          <button type="button" className="ghost" title="Send the last message again" onClick={onRetry}>
            Retry
          </button>
        )}
        {setup && (
          <button type="button" className="ghost" title="Open Settings to set up Mohawer" onClick={onSignIn}>
            Open Settings
          </button>
        )}
      </div>
    </div>
  );
}
