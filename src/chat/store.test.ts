import { describe, it, expect } from "vitest";
import type { Chat, ChatEvent, ChatMessage } from "./types";
import {
  emptyStore, withChats, withChat, withoutChat, withMessages, withSent, withMessage, withLookup,
  applyEvent, markRead, listFor, rowLabel, headerLabel, latestChat, changedBoard, startedNeedsLoad,
} from "./store";
import { withLoaded } from "./useChat";

const chat = (id: number, over: Partial<Chat> = {}): Chat => ({
  id, group_id: 1, group_name: "Tidepool", title: `Chat ${id}`, archived: false, created_at: id, updated_at: id, ...over,
});
const msg = (id: number, chat_id: number, over: Partial<ChatMessage> = {}): ChatMessage => ({
  id, chat_id, role: "mohawer", text: "", engine: "claude", state: "complete", error: null, actions: [], created_at: id, ...over,
});
const act = (ok: boolean) => ({ kind: "create", ok, line: "", story_id: "", story_file: "", component_path: "", undo: null, undone: false, note: null });

const started = () => {
  const c = chat(1);
  return withSent(withChats(emptyStore, [c]), { chat: c, user: msg(10, 1, { role: "user", text: "hi" }), reply: msg(11, 1, { state: "streaming" }) });
};

describe("withSent", () => {
  it("withSent starts a live reply", () => {
    const s = started();
    expect(s.live[1]).toEqual({ messageId: 11, status: "", text: "" });
    expect(s.messages[1].map((m) => m.id)).toEqual([10, 11]);
  });
  it("withSent on an unloaded chat seeds its messages", () => {
    const c = chat(2);
    const s = withSent(withChats(emptyStore, [c]), { chat: c, user: msg(20, 2, { role: "user" }), reply: msg(21, 2) });
    expect(s.chats.map((x) => x.id)).toEqual([2]);
    expect(s.messages[2].map((m) => m.id)).toEqual([20, 21]);
  });
  it("withSent for a chat deleted meanwhile applies nothing", () => {
    const s0 = withChats(emptyStore, [chat(1)]);
    const gone = withSent(s0, { chat: chat(2), user: msg(20, 2, { role: "user" }), reply: msg(21, 2, { state: "streaming" }) });
    expect(gone).toBe(s0);
    const deleted = withoutChat(started(), 1);
    expect(withSent(deleted, { chat: chat(1), user: msg(12, 1, { role: "user" }), reply: msg(13, 1) })).toBe(deleted);
  });
  it("does not duplicate messages already present", () => {
    const s = started();
    const again = withSent(s, { chat: chat(1), user: msg(10, 1, { role: "user" }), reply: msg(11, 1) });
    expect(again.messages[1].map((m) => m.id)).toEqual([10, 11]);
  });
});

describe("applyEvent", () => {
  it("status then tokens build the live text and clear the status", () => {
    let s = applyEvent(started(), { kind: "status", chat_id: 1, message_id: 11, text: "Reading" }, 1);
    expect(s.live[1].status).toBe("Reading");
    s = applyEvent(s, { kind: "token", chat_id: 1, message_id: 11, text: "Hel" }, 1);
    s = applyEvent(s, { kind: "token", chat_id: 1, message_id: 11, text: "lo" }, 1);
    expect(s.live[1]).toEqual({ messageId: 11, status: "", text: "Hello" });
  });
  it("events for another message id are ignored", () => {
    const s0 = started();
    const s = applyEvent(s0, { kind: "token", chat_id: 1, message_id: 99, text: "x" }, 1);
    expect(s).toEqual(s0);
  });
  it("done replaces the message and ends the live reply", () => {
    const s = applyEvent(started(), { kind: "done", chat_id: 1, message: msg(11, 1, { text: "final" }) }, 1);
    expect(s.live[1]).toBeUndefined();
    expect(s.messages[1].find((m) => m.id === 11)?.text).toBe("final");
  });
  it("a done for an older message leaves a newer live reply alone", () => {
    const s = applyEvent(started(), { kind: "done", chat_id: 1, message: msg(5, 1) }, 1);
    expect(s.live[1]?.messageId).toBe(11);
  });
  it("done for a chat not being viewed marks it unread", () => {
    const s = applyEvent(started(), { kind: "done", chat_id: 1, message: msg(11, 1) }, 2);
    expect(s.unread[1]).toBe(true);
  });
  it("done for the viewed chat does not", () => {
    const s = applyEvent(started(), { kind: "done", chat_id: 1, message: msg(11, 1) }, 1);
    expect(s.unread[1]).toBeUndefined();
  });
  it("events for an unknown chat change nothing", () => {
    const s0 = started();
    expect(applyEvent(s0, { kind: "done", chat_id: 77, message: msg(5, 77) }, null)).toBe(s0);
    expect(applyEvent(s0, { kind: "token", chat_id: 77, message_id: 5, text: "x" }, null)).toBe(s0);
  });
  it("error keeps the failed message", () => {
    const failed = msg(11, 1, { state: "failed", error: { kind: "x", message: "boom", resets_at: null } });
    const s = applyEvent(started(), { kind: "error", chat_id: 1, message: failed }, 1);
    expect(s.messages[1].find((m) => m.id === 11)?.state).toBe("failed");
    expect(s.live[1]).toBeUndefined();
  });
});

describe("started (a turn begun outside the app)", () => {
  const sentFor = (c: Chat, userId: number, replyId: number) => ({
    chat: c, user: msg(userId, c.id, { role: "user", text: "status?" }), reply: msg(replyId, c.id, { state: "streaming" }),
  });

  it("started adds an unknown chat and its two messages", () => {
    const s0 = withChats(emptyStore, [chat(1)]);
    const c = chat(5, { title: "Telegram", updated_at: 50 });
    const s = applyEvent(s0, { kind: "started", chat_id: 5, sent: sentFor(c, 50, 51) }, 1);
    expect(s.chats.map((x) => x.id)).toEqual([5, 1]);
    expect(s.chats[0].title).toBe("Telegram");
    expect(s.messages[5].map((m) => m.id)).toEqual([50, 51]);
    expect(s.live[5]).toEqual({ messageId: 51, status: "", text: "" });
    expect(s.unread[5]).toBeUndefined();
  });
  it("started on a known, loaded chat appends both and marks the reply live", () => {
    let s = withMessages(withChats(emptyStore, [chat(1)]), 1, [msg(3, 1, { role: "user" }), msg(4, 1)]);
    const c = chat(1, { updated_at: 99 });
    s = applyEvent(s, { kind: "started", chat_id: 1, sent: sentFor(c, 10, 11) }, null);
    expect(s.chats).toEqual([c]);
    expect(s.messages[1].map((m) => m.id)).toEqual([3, 4, 10, 11]);
    expect(s.messages[1][3].state).toBe("streaming");
    expect(s.live[1]).toEqual({ messageId: 11, status: "", text: "" });
  });
  it("started on a chat whose messages are not loaded adds the chat and loads nothing", () => {
    const s0 = withChats(emptyStore, [chat(2)]);
    const c = chat(2, { updated_at: 7 });
    const s = applyEvent(s0, { kind: "started", chat_id: 2, sent: sentFor(c, 20, 21) }, null);
    expect(s.chats).toEqual([c]);
    expect(s.messages[2]).toBeUndefined();
    expect(s.live[2]).toEqual({ messageId: 21, status: "", text: "" });
  });
  it("the token events that follow started fill the reply", () => {
    let s = applyEvent(emptyStore, { kind: "started", chat_id: 5, sent: sentFor(chat(5), 50, 51) }, 5);
    s = applyEvent(s, { kind: "status", chat_id: 5, message_id: 51, text: "Mohawer is thinking…" }, 5);
    expect(s.live[5].status).toBe("Mohawer is thinking…");
    s = applyEvent(s, { kind: "token", chat_id: 5, message_id: 51, text: "All " }, 5);
    s = applyEvent(s, { kind: "token", chat_id: 5, message_id: 51, text: "green." }, 5);
    expect(s.live[5]).toEqual({ messageId: 51, status: "", text: "All green." });
  });
  it("done after started ends the live reply", () => {
    let s = applyEvent(emptyStore, { kind: "started", chat_id: 5, sent: sentFor(chat(5), 50, 51) }, null);
    const done = msg(51, 5, { text: "All green." });
    s = applyEvent(s, { kind: "done", chat_id: 5, message: done }, null);
    expect(s.live[5]).toBeUndefined();
    expect(s.messages[5]).toEqual([msg(50, 5, { role: "user", text: "status?" }), done]);
    expect(s.unread[5]).toBe(true);
  });

  it("startedNeedsLoad is true for a started event on an unknown chat", () => {
    const s0 = withChats(emptyStore, [chat(1)]);
    expect(startedNeedsLoad(s0, { kind: "started", chat_id: 5, sent: sentFor(chat(5), 50, 51) })).toBe(true);
    expect(startedNeedsLoad(emptyStore, { kind: "started", chat_id: 1, sent: sentFor(chat(1), 10, 11) })).toBe(true);
  });
  it("startedNeedsLoad is false for a known chat", () => {
    const s0 = withChats(emptyStore, [chat(1), chat(2)]);
    expect(startedNeedsLoad(s0, { kind: "started", chat_id: 2, sent: sentFor(chat(2), 20, 21) })).toBe(false);
    const loaded = withMessages(s0, 1, [msg(3, 1)]);
    expect(startedNeedsLoad(loaded, { kind: "started", chat_id: 1, sent: sentFor(chat(1), 10, 11) })).toBe(false);
  });
  it("startedNeedsLoad is false for every other event kind", () => {
    const events: ChatEvent[] = [
      { kind: "status", chat_id: 9, message_id: 91, text: "x" },
      { kind: "token", chat_id: 9, message_id: 91, text: "x" },
      { kind: "done", chat_id: 9, message: msg(91, 9) },
      { kind: "error", chat_id: 9, message: msg(91, 9, { state: "failed" }) },
    ];
    for (const ev of events) expect(startedNeedsLoad(emptyStore, ev)).toBe(false);
  });
  it("the history loaded after started on an unknown chat keeps all seven messages and the live reply", () => {
    const s0 = withChats(emptyStore, [chat(1)]);
    const ev: ChatEvent = { kind: "started", chat_id: 5, sent: sentFor(chat(5), 50, 51) };
    expect(startedNeedsLoad(s0, ev)).toBe(true);
    const s1 = applyEvent(s0, ev, 5);
    const older = [45, 46, 47, 48, 49].map((id) => msg(id, 5, { role: id % 2 ? "user" : "mohawer" }));
    const loaded = [...older, msg(50, 5, { role: "user", text: "status?" }), msg(51, 5, { state: "streaming" })];
    const s = withLoaded(s1, 5, loaded);
    expect(s.messages[5].map((m) => m.id)).toEqual([45, 46, 47, 48, 49, 50, 51]);
    expect(s.live[5]).toEqual({ messageId: 51, status: "", text: "" });
  });
});

describe("store helpers", () => {
  it("markRead clears the mark", () => {
    const s = applyEvent(started(), { kind: "done", chat_id: 1, message: msg(11, 1) }, null);
    expect(markRead(s, 1).unread[1]).toBeUndefined();
  });
  it("withChat inserts or replaces and re-sorts", () => {
    let s = withChats(emptyStore, [chat(1, { updated_at: 5 }), chat(2, { updated_at: 3 })]);
    s = withChat(s, chat(2, { updated_at: 9 }));
    expect(s.chats.map((c) => c.id)).toEqual([2, 1]);
    expect(s.chats).toHaveLength(2);
  });
  it("withMessage replaces by id", () => {
    const s = withMessage(withMessages(emptyStore, 1, [msg(1, 1, { text: "a" })]), msg(1, 1, { text: "b" }));
    expect(s.messages[1][0].text).toBe("b");
  });
  it("withoutChat drops its messages, live reply and unread mark", () => {
    let s = applyEvent(started(), { kind: "token", chat_id: 1, message_id: 11, text: "x" }, null);
    s = { ...s, unread: { 1: true } };
    const r = withoutChat(s, 1);
    expect(r.chats).toEqual([]);
    expect(r.messages[1]).toBeUndefined();
    expect(r.live[1]).toBeUndefined();
    expect(r.unread[1]).toBeUndefined();
  });
});

describe("lists", () => {
  const chats = [chat(1, { group_id: 1 }), chat(2, { group_id: 2, group_name: "Other" }), chat(3, { group_id: 1, archived: true }), chat(4, { group_id: null, group_name: "" })];
  it("listFor a project tab lists only its chats", () => {
    expect(listFor(chats, 2, false).map((c) => c.id)).toEqual([2]);
    expect(listFor(chats, 1, true).map((c) => c.id)).toEqual([1, 3]);
  });
  it("listFor All lists every chat and hides archived unless asked", () => {
    expect(listFor(chats, "all", false).map((c) => c.id)).toEqual([1, 2, 4]);
    expect(listFor(chats, "all", true).map((c) => c.id)).toEqual([1, 2, 3, 4]);
  });
  it("rowLabel prefixes the project on All only", () => {
    expect(rowLabel(chats[0], "all")).toBe("Tidepool · Chat 1");
    expect(rowLabel(chats[0], 1)).toBe("Chat 1");
    expect(rowLabel(chats[3], "all")).toBe("Chat 4");
  });
  it("headerLabel adds the project to a project chat and leaves a General chat alone", () => {
    expect(headerLabel(chats[0])).toBe("Chat 1 · Tidepool");
    expect(headerLabel(chats[3])).toBe("Chat 4");
    expect(headerLabel(chat(5, { group_id: null, group_name: "Old" }))).toBe("Chat 5");
    expect(headerLabel(chat(6, { group_id: 2, group_name: "" }))).toBe("Chat 6");
  });
  it("latestChat skips archived", () => {
    expect(latestChat([chat(3, { archived: true }), chat(1)], "all")).toBe(1);
    expect(latestChat([chat(3, { archived: true })], "all")).toBeNull();
  });
  it("changedBoard ignores a web lookup card", () => {
    expect(changedBoard(msg(1, 1, { actions: [{ ...act(true), kind: "web_lookup" }] }))).toBe(false);
    expect(changedBoard(msg(1, 1, { actions: [{ ...act(true), kind: "web_lookup" }, act(true)] }))).toBe(true);
  });
  it("withLookup replaces the tapped row with the note and adds the reply live", () => {
    let s = withChats(emptyStore, [chat(1)]);
    s = withMessages(s, 1, [msg(5, 1, { actions: [{ ...act(true), kind: "web_lookup" }] })]);
    const note = msg(5, 1, { role: "mezkaa", text: "Looking it up" });
    const reply = msg(6, 1, { state: "streaming" });
    const next = withLookup(s, { chat: chat(1), user: note, reply });
    expect(next.messages[1].map((x) => x.id)).toEqual([5, 6]);
    expect(next.messages[1][0].role).toBe("mezkaa");
    expect(next.live[1].messageId).toBe(6);
  });
  it("changedBoard is true only with an ok action", () => {
    expect(changedBoard(msg(1, 1))).toBe(false);
    expect(changedBoard(msg(1, 1, { actions: [act(false)] }))).toBe(false);
    expect(changedBoard(msg(1, 1, { actions: [act(false), act(true)] }))).toBe(true);
  });
});
