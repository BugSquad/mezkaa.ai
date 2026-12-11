// Chat with Mohawer: TypeScript mirrors of the Rust chat types, with the same field names.

export type Chat = { id: number; group_id: number | null; group_name: string; title: string; archived: boolean; created_at: number; updated_at: number };
export type ChatError = { kind: string; message: string; resets_at: number | null };
export type ActionResult = { kind: string; ok: boolean; line: string; story_id: string; story_file: string; component_path: string; undo: unknown | null; undone: boolean; note: string | null };
export type ChatMessage = { id: number; chat_id: number; role: "user" | "mohawer" | "mezkaa"; text: string; engine: string; state: "complete" | "streaming" | "stopped" | "failed"; error: ChatError | null; actions: ActionResult[]; created_at: number };
export type ChatSent = { chat: Chat; user: ChatMessage; reply: ChatMessage };
export type ChatEvent =
  // A turn started outside the app: what chat_send would have returned.
  | { kind: "started"; chat_id: number; sent: ChatSent }
  | { kind: "status" | "token"; chat_id: number; message_id: number; text: string }
  | { kind: "done" | "error"; chat_id: number; message: ChatMessage };
