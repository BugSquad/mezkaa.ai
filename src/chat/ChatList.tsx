import { useEffect, useRef, useState } from "react";
import { listFor, rowLabel, type ChatStore } from "./store";
import type { Chat } from "./types";

function RowMenu({ chat, onRename, onArchive, onDelete }: { chat: Chat; onRename(): void; onArchive(): void; onDelete(): void }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setOpen(false);
        btn.current?.focus();
      }
    };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("mousedown", down);
      document.removeEventListener("keydown", key);
    };
  }, [open]);
  const pick = (fn: () => void) => () => {
    setOpen(false);
    fn();
  };
  return (
    <div className="chat-menu" ref={ref}>
      <button type="button" ref={btn} className="chat-menu-btn" aria-label="Chat options" title="Chat options" onClick={() => setOpen(!open)}>
        ⋯
      </button>
      {open && (
        <ul className="chat-menu-list">
          <li><button type="button" onClick={pick(onRename)}>Rename</button></li>
          <li><button type="button" onClick={pick(onArchive)}>{chat.archived ? "Unarchive" : "Archive"}</button></li>
          <li><button type="button" onClick={pick(onDelete)}>Delete</button></li>
        </ul>
      )}
    </div>
  );
}

export default function ChatList({
  tab,
  store,
  openChatId,
  showArchived,
  onOpenChat,
  onRename,
  onArchive,
  onDelete,
  onShowArchived,
}: {
  tab: "all" | number;
  store: ChatStore;
  openChatId: number | null;
  showArchived: boolean;
  onOpenChat(id: number | null): void;
  onRename(id: number, title: string): void;
  onArchive(id: number, archived: boolean): void;
  onDelete(id: number): void;
  onShowArchived(show: boolean): void;
}) {
  const rows = listFor(store.chats, tab, showArchived);
  const [editing, setEditing] = useState<number | null>(null);
  const [title, setTitle] = useState("");

  const startRename = (c: Chat) => {
    setTitle(c.title);
    setEditing(c.id);
  };
  const commit = (c: Chat) => {
    const t = title.trim();
    setEditing(null);
    if (t !== "" && t !== c.title) onRename(c.id, t);
  };

  return (
    <aside className="chat-list">
      <button type="button" className="primary chat-new" title="Start a new chat" onClick={() => onOpenChat(null)}>
        ＋ New chat
      </button>
      <div className="chat-rows">
        {rows.length === 0 && <p className="chat-empty">No chats yet.</p>}
        {rows.map((c) => (
          <div key={c.id} className={`chat-item${c.id === openChatId ? " chat-item-open" : ""}${c.archived ? " chat-item-archived" : ""}`}>
            {editing === c.id ? (
              <input
                className="chat-rename"
                autoFocus
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                onBlur={() => setEditing(null)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") commit(c);
                  else if (e.key === "Escape") setEditing(null);
                }}
              />
            ) : (
              <button type="button" className="chat-item-main" title={rowLabel(c, tab)} onClick={() => onOpenChat(c.id)}>
                {store.unread[c.id] && <span className="chat-dot" title="Unread" />}
                <span className="chat-item-label">{rowLabel(c, tab)}</span>
              </button>
            )}
            <RowMenu
              chat={c}
              onRename={() => startRename(c)}
              onArchive={() => onArchive(c.id, !c.archived)}
              onDelete={() => onDelete(c.id)}
            />
          </div>
        ))}
      </div>
      <label className="chat-archived-toggle">
        <input type="checkbox" checked={showArchived} onChange={(e) => onShowArchived(e.target.checked)} />
        Show archived
      </label>
    </aside>
  );
}
