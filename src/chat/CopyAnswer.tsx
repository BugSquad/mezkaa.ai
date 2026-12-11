import { useCopied } from "./useCopied";

// The copy icon under a finished reply: the whole answer on the clipboard, nothing to select.
export default function CopyAnswer({ text }: { text: string }) {
  const [copied, copy] = useCopied();
  const label = copied ? "Copied" : "Copy this answer";
  return (
    <button type="button" className={`chat-copy${copied ? " chat-copy-done" : ""}`} title={label} aria-label={label} onClick={() => copy(text)}>
      <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        {copied ? (
          <path d="M3 8.5l3.2 3.2L13 5" />
        ) : (
          <>
            <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
            <path d="M10.5 5.5V4A1.5 1.5 0 0 0 9 2.5H4A1.5 1.5 0 0 0 2.5 4v5A1.5 1.5 0 0 0 4 10.5h1.5" />
          </>
        )}
      </svg>
    </button>
  );
}
