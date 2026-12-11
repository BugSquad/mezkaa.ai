// Chat state as plain data: the reducer-style helpers App.tsx uses to hold chats, messages,
// live replies and unread marks, plus the list helpers the chat list uses.
import type { Chat, ChatEvent, ChatMessage, ChatSent } from "./types";

export type Live = { messageId: number; status: string; text: string };
export type ChatStore = {
  chats: Chat[];
  messages: Record<number, ChatMessage[]>;
  live: Record<number, Live>;
  unread: Record<number, true>;
};

export const emptyStore: ChatStore = { chats: [], messages: {}, live: {}, unread: {} };

const sortChats = (chats: Chat[]): Chat[] =>
  [...chats].sort((a, b) => b.updated_at - a.updated_at || b.id - a.id);

function omit<T>(rec: Record<number, T>, key: number): Record<number, T> {
  const { [key]: _gone, ...rest } = rec;
  return rest;
}

export function withChats(s: ChatStore, chats: Chat[]): ChatStore {
  return { ...s, chats: sortChats(chats) };
}

export function withChat(s: ChatStore, chat: Chat): ChatStore {
  return { ...s, chats: sortChats([...s.chats.filter((c) => c.id !== chat.id), chat]) };
}

export function withoutChat(s: ChatStore, chatId: number): ChatStore {
  return {
    chats: s.chats.filter((c) => c.id !== chatId),
    messages: omit(s.messages, chatId),
    live: omit(s.live, chatId),
    unread: omit(s.unread, chatId),
  };
}

export function withMessages(s: ChatStore, chatId: number, messages: ChatMessage[]): ChatStore {
  return { ...s, messages: { ...s.messages, [chatId]: messages } };
}

/** A `chat_send` / `chat_retry` result: its messages and a live reply. A
 *  result for a chat no longer in the store (deleted meanwhile) changes nothing. */
export function withSent(s: ChatStore, sent: ChatSent): ChatStore {
  const { chat, user, reply } = sent;
  if (!s.chats.some((c) => c.id === chat.id)) return s;
  const withList = withChat(s, chat);
  const have = s.messages[chat.id];
  let list: ChatMessage[];
  if (have === undefined) {
    list = [user, reply];
  } else {
    list = [...have];
    for (const m of [user, reply]) if (!list.some((x) => x.id === m.id)) list.push(m);
  }
  return {
    ...withList,
    messages: { ...s.messages, [chat.id]: list },
    live: { ...s.live, [chat.id]: { messageId: reply.id, status: "", text: "" } },
  };
}

/** A `chat_web_lookup` result: the tapped row is already stored and has turned
 *  into Mezkaa's note (`sent.user`), which `withSent` would not replace. */
export function withLookup(s: ChatStore, sent: ChatSent): ChatStore {
  return withSent(withMessage(s, sent.user), sent);
}

export function withMessage(s: ChatStore, message: ChatMessage): ChatStore {
  const list = s.messages[message.chat_id];
  if (!list) return s;
  return { ...s, messages: { ...s.messages, [message.chat_id]: list.map((m) => (m.id === message.id ? message : m)) } };
}

/** A `started` event (a turn begun outside the app), applied as `withSent`
 *  applies a send of the store's own: the chat is added or replaced, the
 *  reply is live, and the two messages are added to a loaded list. A chat new
 *  to the store gets them as its list, and its history is loaded after
 *  (`startedNeedsLoad`); a known chat whose messages are not
 *  loaded gets none, and its first load brings them with the rest. */
function withStarted(s: ChatStore, sent: ChatSent): ChatStore {
  const known = s.chats.some((c) => c.id === sent.chat.id);
  const unloaded = known && s.messages[sent.chat.id] === undefined;
  const applied = withSent(withChat(s, sent.chat), sent);
  return unloaded ? { ...applied, messages: s.messages } : applied;
}

/** A `started` event for a chat the store did not know (`s` is the store
 *  before the event is applied): `withStarted` seeds its list with the two new
 *  messages only, so its history must be loaded (`withLoaded` merges them). */
export function startedNeedsLoad(s: ChatStore, ev: ChatEvent): boolean {
  return ev.kind === "started" && !s.chats.some((c) => c.id === ev.chat_id);
}

export function applyEvent(s: ChatStore, ev: ChatEvent, viewing: number | null): ChatStore {
  // The one event applied for a chat the store does not know yet.
  if (ev.kind === "started") return withStarted(s, ev.sent);
  if (!s.chats.some((c) => c.id === ev.chat_id)) return s;
  if (!("message" in ev)) {
    const live = s.live[ev.chat_id];
    if (!live || live.messageId !== ev.message_id) return s;
    const next: Live =
      ev.kind === "status" ? { ...live, status: ev.text } : { ...live, status: "", text: live.text + ev.text };
    return { ...s, live: { ...s.live, [ev.chat_id]: next } };
  }
  const replaced = withMessage(s, ev.message);
  return {
    ...replaced,
    live: s.live[ev.chat_id]?.messageId === ev.message.id ? omit(s.live, ev.chat_id) : s.live,
    unread: viewing !== ev.chat_id ? { ...s.unread, [ev.chat_id]: true } : s.unread,
  };
}

export function markRead(s: ChatStore, chatId: number): ChatStore {
  return { ...s, unread: omit(s.unread, chatId) };
}

export function listFor(chats: Chat[], tab: "all" | number, showArchived: boolean): Chat[] {
  return chats.filter((c) => (tab === "all" || c.group_id === tab) && (showArchived || !c.archived));
}

export function rowLabel(chat: Chat, tab: "all" | number): string {
  return tab === "all" && chat.group_name !== "" ? `${chat.group_name} · ${chat.title}` : chat.title;
}

/** The open chat's header: its title, then the project it belongs to (none for a General chat). */
export function headerLabel(chat: Chat): string {
  return chat.group_id !== null && chat.group_name !== "" ? `${chat.title} · ${chat.group_name}` : chat.title;
}

export function latestChat(chats: Chat[], tab: "all" | number): number | null {
  return listFor(chats, tab, false)[0]?.id ?? null;
}

export function changedBoard(message: ChatMessage): boolean {
  // A web lookup card changes nothing on the Board.
  return message.actions.some((a) => a.ok && a.kind !== "web_lookup");
}
