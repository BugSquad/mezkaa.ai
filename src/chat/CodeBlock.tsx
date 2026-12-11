import type { ReactNode } from "react";
import { useCopied } from "./useCopied";

// A fenced code block: language header, Copy button, and the highlighted code as children.
export default function CodeBlock({ language, text, children }: { language: string; text: string; children: ReactNode }) {
  const [copied, copy] = useCopied();
  return (
    <div className="chat-code">
      <div className="chat-code-head">
        <span>{language || "text"}</span>
        <button type="button" onClick={() => copy(text)}>
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre>{children}</pre>
    </div>
  );
}
