// Rules for the chat input box: which key sends, whether the text can be sent, the length limit.

export const MESSAGE_MAX = 16000;

export function sendKey(e: { key: string; shiftKey: boolean; isComposing: boolean }): "send" | "newline" | null {
  if (e.key !== "Enter" || e.isComposing) return null;
  return e.shiftKey ? "newline" : "send";
}

export function canSend(text: string, replying: boolean): boolean {
  return !replying && text.trim() !== "" && [...text].length <= MESSAGE_MAX;
}

export function overLimit(text: string): string | null {
  const n = [...text].length;
  if (n <= MESSAGE_MAX) return null;
  return `${n.toLocaleString("en-US")} of ${MESSAGE_MAX.toLocaleString("en-US")} characters`;
}
