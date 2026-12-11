import { describe, it, expect } from "vitest";
import { applyEvent, emptyStore, withChats, withMessages, withSent, type ChatStore } from "./store";
import type { Chat, ChatEvent, ChatMessage, ChatSent } from "./types";
import { draftKey, replay, shownChat, withListed, withLoaded, withRetried, withoutOpen } from "./useChat";

const chat = (id: number, over: Partial<Chat> = {}): Chat => ({
  id, group_id: 1, group_name: "P", title: `c${id}`, archived: false, created_at: id, updated_at: id, ...over,
});
const msg = (id: number, over: Partial<ChatMessage> = {}): ChatMessage => ({
  id, chat_id: 1, role: "mohawer", text: "", engine: "claude", state: "complete", error: null, actions: [], created_at: 0, ...over,
});
const user = (id: number, text = "hi") => msg(id, { role: "user", text, engine: "" });
const status = (message_id: number, text: string): ChatEvent => ({ kind: "status", chat_id: 1, message_id, text });
const token = (message_id: number, text: string): ChatEvent => ({ kind: "token", chat_id: 1, message_id, text });
const done = (m: ChatMessage): ChatEvent => ({ kind: "done", chat_id: 1, message: m });

// Chat 1 with a finished first exchange loaded.
const loaded: ChatStore = withMessages(withChats(emptyStore, [chat(1)]), 1, [user(1), msg(2, { text: "first" })]);
const sent: ChatSent = { chat: chat(1, { updated_at: 9 }), user: user(3, "again"), reply: msg(4, { state: "streaming" }) };

// What the hook does when chat_send / chat_retry resolves: the events that
// arrived while the command was in flight are replayed after the result.
const resolveSend = (s: ChatStore, early: ChatEvent[]) => replay(withSent(s, sent), early, 1);
const afterEvents = (s: ChatStore, evs: ChatEvent[]) => evs.reduce((acc, ev) => applyEvent(acc, ev, 1), s);

describe("send: events that beat chat_send's result", () => {
  it("keeps the first tokens and the status", () => {
    // Applied as they arrive (ignored: no live reply yet), then replayed.
    const early = [status(4, "Reading the board"), token(4, "Hel"), token(4, "lo")];
    const s = resolveSend(afterEvents(loaded, early), early);
    expect(s.live[1]).toEqual({ messageId: 4, status: "", text: "Hello" });
    expect(s.messages[1].map((m) => m.id)).toEqual([1, 2, 3, 4]);
  });

  it("applies a done that arrived before the result: the finished reply shows, nothing is live", () => {
    const final = msg(4, { text: "Hello" });
    const early = [token(4, "Hello"), done(final)];
    const s = resolveSend(afterEvents(loaded, early), early);
    expect(s.live[1]).toBeUndefined();
    expect(s.messages[1][3]).toEqual(final);
  });

  it("ends the same whether the events come before or after the result", () => {
    const evs = [status(4, "Thinking"), token(4, "A"), token(4, "B")];
    const before = resolveSend(afterEvents(loaded, evs), evs);
    const after = afterEvents(withSent(loaded, sent), evs);
    expect(before).toEqual(after);
  });
});

describe("withRetried", () => {
  const failed = msg(2, { state: "failed", error: { kind: "engine", message: "boom", resets_at: null } });
  const withFailed = withMessages(withChats(emptyStore, [chat(1)]), 1, [user(1), failed]);
  const retried: ChatSent = { chat: chat(1, { updated_at: 9 }), user: user(1), reply: msg(5, { state: "streaming" }) };

  it("drops the failed reply the Rust side deleted and makes the new one live", () => {
    const s = withRetried(withFailed, retried);
    expect(s.messages[1].map((m) => m.id)).toEqual([1, 5]);
    expect(s.live[1]).toEqual({ messageId: 5, status: "", text: "" });
  });

  it("applies nothing when the chat was deleted before chat_retry resolved", () => {
    const deleted = withChats(emptyStore, []);
    expect(withRetried(deleted, retried)).toBe(deleted);
  });

  it("ends the same whether the first status arrives before or after chat_retry resolves", () => {
    const evs = [status(5, "Reading"), token(5, "Hi")];
    const before = replay(withRetried(afterEvents(withFailed, evs), retried), evs, 1);
    const after = afterEvents(withRetried(withFailed, retried), evs);
    expect(before).toEqual(after);
    expect(after.live[1]).toEqual({ messageId: 5, status: "", text: "Hi" });
  });
});

describe("withLoaded", () => {
  it("loads into a chat that has no messages yet", () => {
    const s = withLoaded(withChats(emptyStore, [chat(1)]), 1, [user(1), msg(2)]);
    expect(s.messages[1].map((m) => m.id)).toEqual([1, 2]);
  });

  it("keeps messages sent after the load was taken", () => {
    // The open-time load was in flight when the user sent.
    const s = withLoaded(withSent(withChats(emptyStore, [chat(1)]), sent), 1, [user(1), msg(2)]);
    expect(s.messages[1].map((m) => m.id)).toEqual([1, 2, 3, 4]);
    expect(s.live[1]?.messageId).toBe(4);
  });

  it("never turns a finished reply back into a streaming one", () => {
    const final = msg(4, { text: "done text" });
    const s0 = afterEvents(withSent(loaded, sent), [done(final)]);
    const s = withLoaded(s0, 1, [user(1), msg(2, { text: "first" }), user(3, "again"), msg(4, { state: "streaming" })]);
    expect(s.messages[1][3]).toEqual(final);
  });

  it("takes a finished reply from the load and drops its live record", () => {
    const s = withLoaded(withSent(loaded, sent), 1, [user(1), msg(2, { text: "first" }), user(3, "again"), msg(4, { text: "all of it" })]);
    expect(s.messages[1][3].text).toBe("all of it");
    expect(s.live[1]).toBeUndefined();
  });

  it("drops a message the load no longer has when newer ones exist", () => {
    // A failed reply deleted by Retry does not come back from a reload.
    const s0 = withMessages(withChats(emptyStore, [chat(1)]), 1, [user(1), msg(2, { state: "failed" })]);
    const s = withLoaded(s0, 1, [user(1), msg(5, { state: "streaming" })]);
    expect(s.messages[1].map((m) => m.id)).toEqual([1, 5]);
  });
});

describe("withListed", () => {
  it("takes the listed chats and keeps a chat made since the list was asked for", () => {
    const s0 = withChats(emptyStore, [chat(1, { title: "old" }), chat(7)]);
    const s = withListed(s0, [chat(1, { title: "new", archived: true }), chat(2)]);
    expect(s.chats.map((c) => c.id).sort()).toEqual([1, 2, 7]);
    expect(s.chats.find((c) => c.id === 1)).toMatchObject({ title: "new", archived: true });
  });
});

describe("shownChat", () => {
  // Newest first, as the store keeps them.
  const chats = [chat(3, { group_id: 2, updated_at: 20 }), chat(2, { updated_at: 9 }), chat(1, { updated_at: 5 })];
  it("is the chat opened on the tab, null for a new chat, else the tab's latest", () => {
    expect(shownChat({ "1": 1 }, chats, 1)).toBe(1);
    expect(shownChat({ "1": null }, chats, 1)).toBeNull();
    expect(shownChat({}, chats, 1)).toBe(2);
    expect(shownChat({}, chats, "all")).toBe(3);
    expect(shownChat({}, [], "all")).toBeNull();
  });
  it("falls back to the latest when the opened chat is gone", () => {
    expect(shownChat({ "1": 42 }, chats, 1)).toBe(2);
  });
});

describe("withoutOpen", () => {
  it("forgets the chat on every tab it is open on, so each opens its next one", () => {
    expect(withoutOpen({ all: 3, "2": 3, "1": 1, "4": null }, 3)).toEqual({ "1": 1, "4": null });
  });
});

describe("draftKey", () => {
  it("is the chat id, or new:<tab> for a new chat", () => {
    expect(draftKey(1, 7)).toBe("7");
    expect(draftKey(1, null)).toBe("new:1");
    expect(draftKey("all", null)).toBe("new:all");
  });
});
