// The chat's state and handlers, called once from App.tsx (which stays the
// owner: no context, no state library). App hands in what the chat needs from
// the frame (the tab, whether Chat is the screen, and the frame's moves); the
// hook gives back ChatScreen's props and what App calls when a project goes.
//
// Every callback handed to ChatScreen is stable (the bubbles are memoised):
// handlers reach the current tab, chat and App's functions through refs.
//
// Event order: a turn's events can reach the UI before the promise of the
// `chat_send` / `chat_retry` that started it. While one of those commands is
// in flight for a chat, its events are kept in a buffer (and applied as usual,
// which ignores them, as no reply is live yet); when the command resolves, the
// result is applied and the buffer replayed onto it in the same update. So the
// first tokens are never lost and an early `done` still finishes the reply.
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ask, message as showMessage } from "@tauri-apps/plugin-dialog";
import type { Nav, SettingsPart } from "../shell/frame/nav";
import type { TabId } from "../shell/frame/tabs";
import {
  applyEvent,
  changedBoard,
  emptyStore,
  latestChat,
  markRead,
  startedNeedsLoad,
  withChat,
  withChats,
  withMessage,
  withMessages,
  withSent,
  withLookup,
  withoutChat,
  type ChatStore,
} from "./store";
import type { ActionResult, Chat, ChatEvent, ChatMessage, ChatSent } from "./types";
import type { IdeaEvent, IdeaView } from "./idea";
import type { SaveInput } from "./SaveCard";

// ---- pure helpers (tested in useChat.test.ts) ----

/** The draft's key: the chat's id, or `new:<tab>` for a new, unsent chat. */
export const draftKey = (tab: TabId, chatId: number | null): string => (chatId === null ? `new:${tab}` : String(chatId));

/** The chat shown on `tab`: the one opened there (null = a new chat) while it
 *  still exists, else the tab's most recent. */
export function shownChat(open: Record<string, number | null>, chats: Chat[], tab: TabId): number | null {
  const k = String(tab);
  if (k in open) {
    const id = open[k];
    if (id === null || chats.some((c) => c.id === id)) return id;
  }
  return latestChat(chats, tab);
}

/** `open` without `chatId` on any tab: each such tab then shows its next chat. */
export function withoutOpen(open: Record<string, number | null>, chatId: number): Record<string, number | null> {
  return Object.fromEntries(Object.entries(open).filter(([, id]) => id !== chatId));
}

/** Replays the events that arrived while a send or retry was in flight. */
export function replay(s: ChatStore, events: ChatEvent[], viewing: number | null): ChatStore {
  return events.reduce((acc, ev) => applyEvent(acc, ev, viewing), s);
}

/** `chat_retry`'s result: the failed reply (the message after `user`, which
 *  the Rust side deleted) goes, and the new reply is live, as `withSent`.
 *  Nothing changes when the chat was deleted meanwhile. */
export function withRetried(s: ChatStore, sent: ChatSent): ChatStore {
  if (!s.chats.some((c) => c.id === sent.chat.id)) return s;
  const have = s.messages[sent.chat.id];
  const base = have ? withMessages(s, sent.chat.id, have.filter((m) => m.id <= sent.user.id)) : s;
  return withSent(base, sent);
}

/** A `chat_messages` result merged with what the store already has: the
 *  loaded list, plus the messages newer than it (sent while it loaded); a
 *  finished message is never replaced by a streaming copy; a live record whose
 *  message is finished goes. */
export function withLoaded(s: ChatStore, chatId: number, loaded: ChatMessage[]): ChatStore {
  const have = s.messages[chatId];
  let list = loaded;
  if (have) {
    const top = loaded.reduce((mx, m) => Math.max(mx, m.id), -Infinity);
    const byId = new Map(have.map((m) => [m.id, m]));
    list = [
      ...loaded.map((m) => {
        const h = byId.get(m.id);
        return h && m.state === "streaming" && h.state !== "streaming" ? h : m;
      }),
      ...have.filter((m) => m.id > top),
    ];
  }
  const next = withMessages(s, chatId, list);
  const live = s.live[chatId];
  if (live && list.some((m) => m.id === live.messageId && m.state !== "streaming")) {
    const { [chatId]: _gone, ...rest } = next.live;
    return { ...next, live: rest };
  }
  return next;
}

/** A `chat_list` result: the listed chats, plus any chat made since the list
 *  was asked for. */
export function withListed(s: ChatStore, listed: Chat[]): ChatStore {
  const ids = new Set(listed.map((c) => c.id));
  return withChats(s, [...listed, ...s.chats.filter((c) => !ids.has(c.id))]);
}

function omitKey<T>(rec: Record<string, T>, key: string): Record<string, T> {
  if (!(key in rec)) return rec;
  const { [key]: _gone, ...rest } = rec;
  return rest;
}

// ---- the hook ----

/** What the chat needs from App's frame. */
export type ChatHost = {
  tab: TabId;
  /** Chat is the screen shown. */
  onChatScreen: boolean;
  goTab(id: TabId): void;
  changeNav(n: Nav): void;
  setSettingsPart(p: SettingsPart): void;
  /** Picks the Board's component of project `groupId`. */
  pickBoardComponent(groupId: number, path: string): void;
  /** A ticket was created, moved or undone: reload the Board, Needs-you and the counts. */
  onBoardChanged(): void;
  /** A chat turn ended (done, failed or stopped): its usage reading may have changed the meters. */
  onTurnEnded(): void;
  /** Open this created ticket on the Board (the Board shows its panel once the stories load). */
  openStoryOnBoard(action: ActionResult): void;
  /** An idea was saved as a project: reload the project list. */
  onIdeaSaved(): void;
};

export function useChat(host: ChatHost) {
  const [chatStore, setChatStore] = useState<ChatStore>(emptyStore);
  // The chat open per tab, keyed by String(tab); null = a new chat; unset =
  // the tab's most recent (see shownChat). For the app session only.
  const [openChat, setOpenChat] = useState<Record<string, number | null>>({});
  // Drafts, keyed by draftKey.
  const [chatDrafts, setChatDrafts] = useState<Record<string, string>>({});
  // A refused send (or stop, retry, undo), shown above the composer; keyed by draftKey.
  const [notices, setNotices] = useState<Record<string, string>>({});
  const [showArchivedChats, setShowArchivedChats] = useState(false);
  // Each chat's idea session (track, save card, the project made), from
  // `idea_get` on opening and `idea-event` after.
  const [ideas, setIdeas] = useState<Record<number, IdeaView>>({});
  const ideaAsked = useRef(new Set<number>());

  const shown = shownChat(openChat, chatStore.chats, host.tab);
  const viewing = host.onChatScreen ? shown : null;
  const key = draftKey(host.tab, shown);

  // For the stable callbacks and the one event listener.
  const hostRef = useRef(host);
  hostRef.current = host;
  const shownRef = useRef(shown);
  shownRef.current = shown;
  const viewingRef = useRef(viewing);
  viewingRef.current = viewing;
  const keyRef = useRef(key);
  keyRef.current = key;
  const storeRef = useRef(chatStore);
  storeRef.current = chatStore;
  // Chats with a chat_send / chat_retry in flight, and the events seen meanwhile.
  const inflight = useRef(new Map<number, ChatEvent[]>());
  // Draft keys with a send or retry under way: a second one is ignored.
  const busy = useRef(new Set<string>());
  // Per chat, the newest chat_messages request: only its answer lands.
  const loadSeq = useRef(new Map<number, number>());
  // Undos in flight, keyed `${messageId}:${index}`: a second press is ignored.
  const undoing = useRef(new Set<string>());

  const setNotice = useCallback((k: string, text: string | null) => {
    setNotices((n) => (text === null ? omitKey(n, k) : { ...n, [k]: text }));
  }, []);

  const loadMessages = useCallback((chatId: number) => {
    const seq = (loadSeq.current.get(chatId) ?? 0) + 1;
    loadSeq.current.set(chatId, seq);
    invoke<ChatMessage[]>("chat_messages", { chatId }).then(
      (msgs) => {
        if (loadSeq.current.get(chatId) !== seq) return;
        setChatStore((s) => (s.chats.some((c) => c.id === chatId) ? withLoaded(s, chatId, msgs) : s));
      },
      () => {},
    );
  }, []);

  const reloadChats = useCallback(() => {
    invoke<Chat[]>("chat_list").then(
      (list) => setChatStore((s) => withListed(s, list)),
      () => {},
    );
  }, []);

  // Launch: the chat list.
  useEffect(() => { reloadChats(); }, [reloadChats]);

  // One listener for the app's life.
  useEffect(() => {
    const un = listen<ChatEvent>("chat-event", (e) => {
      const ev = e.payload;
      const buffered = inflight.current.get(ev.chat_id);
      if (buffered) buffered.push(ev);
      const v = viewingRef.current;
      // Read on the store before this event: a chat new to it may already
      // have a history, which nothing else would load (an extra load, when the
      // rendered store lags, is harmless: withLoaded merges).
      const needsLoad = startedNeedsLoad(storeRef.current, ev);
      setChatStore((s) => applyEvent(s, ev, v));
      if (needsLoad) loadMessages(ev.chat_id);
      // Only `done` and `error` end a turn. `started` (a turn begun outside
      // the app) carries no `message`: applyEvent adds its chat, its two
      // messages and the live reply, and the events that follow fill it.
      if (!("message" in ev)) return;
      // The turn is over: a "still answering" refusal shown for this chat goes.
      // An existing chat's notice key is its id on every tab (draftKey).
      setNotice(draftKey(hostRef.current.tab, ev.chat_id), null);
      hostRef.current.onTurnEnded();
      // A finished turn whose message is not in the loaded list (and no
      // send or retry will bring it): reload that chat's messages.
      const list = storeRef.current.messages[ev.chat_id];
      if (!buffered && list && !list.some((m) => m.id === ev.message.id)) loadMessages(ev.chat_id);
      if (ev.kind === "done" && changedBoard(ev.message)) hostRef.current.onBoardChanged();
    });
    return () => { void un.then((f) => f()); };
  }, [loadMessages, setNotice]);

  // The idea session's changes. An event with no card closes the card: the
  // held brief was dropped, or the session ended.
  useEffect(() => {
    const un = listen<IdeaEvent>("idea-event", (e) => {
      const { chat_id, ...view } = e.payload;
      ideaAsked.current.add(chat_id);
      setIdeas((m) => ({ ...m, [chat_id]: view }));
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // Opening a chat asks once for its idea session.
  useEffect(() => {
    if (viewing === null || ideaAsked.current.has(viewing)) return;
    const id = viewing;
    ideaAsked.current.add(id);
    invoke<IdeaView | null>("idea_get", { chatId: id }).then(
      (v) => {
        // An event that came meanwhile is newer.
        if (v) setIdeas((m) => (id in m ? m : { ...m, [id]: v }));
      },
      () => { ideaAsked.current.delete(id); },
    );
  }, [viewing]);

  // Opening a chat (on the Chat screen) loads its messages once, and reads it.
  const hasMessages = viewing !== null && chatStore.messages[viewing] !== undefined;
  useEffect(() => {
    if (viewing !== null && !hasMessages) loadMessages(viewing);
  }, [viewing, hasMessages, loadMessages]);
  const unreadShown = viewing !== null && chatStore.unread[viewing] === true;
  useEffect(() => {
    if (viewing !== null && unreadShown) setChatStore((s) => markRead(s, viewing));
  }, [viewing, unreadShown]);

  const onDraft = useCallback((text: string) => {
    const k = keyRef.current;
    setChatDrafts((d) => ({ ...d, [k]: text }));
  }, []);

  const onOpenChat = useCallback((id: number | null) => {
    const t = String(hostRef.current.tab);
    setOpenChat((o) => ({ ...o, [t]: id }));
  }, []);

  // Runs `cmd` for chat `id` with its events buffered, then applies `apply`
  // to the result and the buffered events in one update. Null when refused
  // (the refusal is shown as a notice under `k`).
  const inFlight = useCallback(
    async (id: number, k: string, cmd: () => Promise<ChatSent>, apply: (s: ChatStore, sent: ChatSent) => ChatStore): Promise<ChatSent | null> => {
      inflight.current.set(id, []);
      let sent: ChatSent;
      try {
        sent = await cmd();
      } catch (err) {
        inflight.current.delete(id);
        setNotice(k, String(err));
        return null;
      }
      const early = inflight.current.get(id) ?? [];
      inflight.current.delete(id);
      const v = viewingRef.current;
      setChatStore((s) => replay(apply(s, sent), early, v));
      return sent;
    },
    [setNotice],
  );

  const onSend = useCallback((text: string) => {
    const tab = hostRef.current.tab;
    const startId = shownRef.current;
    const startKey = draftKey(tab, startId);
    if (busy.current.has(startKey)) return;
    busy.current.add(startKey);
    setNotice(startKey, null);
    let k = startKey;
    void (async () => {
      try {
        let id = startId;
        if (id === null) {
          // A new chat: create it, open it, and move the draft to it.
          let chat: Chat;
          try {
            chat = await invoke<Chat>("chat_create", { groupId: tab === "all" ? null : tab });
          } catch (err) {
            setNotice(startKey, String(err));
            return;
          }
          id = chat.id;
          const nk = String(chat.id);
          k = nk;
          busy.current.add(nk);
          setChatStore((s) => withMessages(withChat(s, chat), chat.id, []));
          setOpenChat((o) => ({ ...o, [String(tab)]: chat.id }));
          setChatDrafts((d) => ({ ...omitKey(d, startKey), [nk]: d[startKey] ?? text }));
        }
        const chatId = id;
        const sent = await inFlight(chatId, k, () => invoke<ChatSent>("chat_send", { chatId, text }), withSent);
        // Sent: the draft clears, unless it was changed meanwhile. Refused: it stays.
        const dk = k;
        if (sent) setChatDrafts((d) => (d[dk] === text ? omitKey(d, dk) : d));
      } finally {
        busy.current.delete(startKey);
        busy.current.delete(k);
      }
    })();
  }, [inFlight, setNotice]);

  const onStop = useCallback(() => {
    const id = shownRef.current;
    if (id === null) return;
    const k = String(id);
    invoke("chat_cancel", { chatId: id }).catch((err) => setNotice(k, String(err)));
  }, [setNotice]);

  const onRetry = useCallback(() => {
    const id = shownRef.current;
    if (id === null) return;
    const k = String(id);
    if (busy.current.has(k)) return;
    busy.current.add(k);
    setNotice(k, null);
    void (async () => {
      try {
        // A load still in flight predates the retry and could bring back the
        // deleted reply: it no longer lands. The list is already loaded.
        loadSeq.current.set(id, (loadSeq.current.get(id) ?? 0) + 1);
        await inFlight(id, k, () => invoke<ChatSent>("chat_retry", { chatId: id }), withRetried);
      } finally {
        busy.current.delete(k);
      }
    })();
  }, [inFlight, setNotice]);

  const onUndo = useCallback((messageId: number, index: number) => {
    const k = keyRef.current;
    const u = `${messageId}:${index}`;
    if (undoing.current.has(u)) return;
    undoing.current.add(u);
    invoke<ChatMessage>("chat_undo", { messageId, index })
      .then(
        (m) => {
          setChatStore((s) => withMessage(s, m));
          hostRef.current.onBoardChanged();
        },
        (err) => setNotice(k, String(err)),
      )
      .finally(() => undoing.current.delete(u));
  }, [setNotice]);

  // The tap on a "Look it up" card: the tapped row turns into Mezkaa's note and
  // a follow-up reply starts, as a send does.
  const onLookUp = useCallback((messageId: number, index: number) => {
    const id = shownRef.current;
    if (id === null) return;
    const k = String(id);
    if (busy.current.has(k)) return;
    busy.current.add(k);
    setNotice(k, null);
    void (async () => {
      try {
        await inFlight(id, k, () => invoke<ChatSent>("chat_web_lookup", { messageId, index }), withLookup);
      } finally {
        busy.current.delete(k);
      }
    })();
  }, [inFlight, setNotice]);

  const onOpenStory = useCallback((action: ActionResult) => {
    const h = hostRef.current;
    const chat = storeRef.current.chats.find((c) => c.id === shownRef.current);
    const gid = h.tab !== "all" ? h.tab : chat?.group_id ?? null;
    if (gid === null) return;
    if (h.tab === "all") h.goTab(gid);
    if (action.component_path) h.pickBoardComponent(gid, action.component_path);
    h.openStoryOnBoard(action);
    h.changeNav("board");
  }, []);

  const onRename = useCallback((id: number, title: string) => {
    invoke<Chat>("chat_rename", { chatId: id, title }).then(
      (c) => setChatStore((s) => withChat(s, c)),
      (err) => void showMessage(String(err), { title: "Rename chat", kind: "error" }),
    );
  }, []);

  const onArchive = useCallback((id: number, archived: boolean) => {
    invoke<Chat>("chat_archive", { chatId: id, archived }).then(
      (c) => {
        setChatStore((s) => withChat(s, c));
        // An archived chat that was open: each tab opens its next one.
        if (archived) setOpenChat((o) => withoutOpen(o, id));
      },
      (err) => void showMessage(String(err), { title: archived ? "Archive chat" : "Unarchive chat", kind: "error" }),
    );
  }, []);

  const onDelete = useCallback((id: number) => {
    void (async () => {
      const ok = await ask("Delete this chat? This cannot be undone.", {
        title: "Delete chat", kind: "warning", okLabel: "Delete", cancelLabel: "Cancel",
      });
      if (!ok) return;
      try {
        await invoke("chat_delete", { chatId: id });
      } catch (err) {
        await showMessage(String(err), { title: "Delete chat", kind: "error" });
        return;
      }
      const k = String(id);
      setChatStore((s) => withoutChat(s, id));
      setOpenChat((o) => withoutOpen(o, id));
      setChatDrafts((d) => omitKey(d, k));
      setNotices((n) => omitKey(n, k));
    })();
  }, []);

  const onPrefill = useCallback((text: string) => {
    const k = keyRef.current;
    setChatDrafts((d) => ({ ...d, [k]: text }));
  }, []);

  const onNotYet = useCallback(() => {
    const id = shownRef.current;
    if (id === null) return;
    setIdeas((m) => (m[id] ? { ...m, [id]: { ...m[id], card: null } } : m));
    invoke("idea_not_yet", { chatId: id }).catch((err) => setNotice(String(id), String(err)));
  }, [setNotice]);

  /** The card's save. Null on success, else the words for the card. */
  const onSaveIdea = useCallback(async (i: SaveInput): Promise<string | null> => {
    const id = shownRef.current;
    if (id === null) return "There is no chat to save.";
    let group: number;
    try {
      group = await invoke<number>("idea_save", {
        chatId: id,
        pick: i.pick,
        folder: i.folder,
        save: { name: i.name, checks: i.checks, github: i.github },
      });
    } catch (err) {
      return String(err);
    }
    setIdeas((m) => (m[id] ? { ...m, [id]: { ...m[id], active: false, card: null, created_group: group } } : m));
    // The chat moved under the project and gained a note.
    loadMessages(id);
    reloadChats();
    hostRef.current.onIdeaSaved();
    return null;
  }, [loadMessages, reloadChats]);

  const onOpenRoadmap = useCallback((groupId: number) => {
    const h = hostRef.current;
    h.goTab(groupId);
    h.changeNav("roadmap");
  }, []);

  const onSignIn = useCallback(() => {
    const h = hostRef.current;
    h.setSettingsPart("mezkaa");
    h.changeNav("settings");
  }, []);

  /** A project was removed: its chats come back archived and without a
   *  project, and its tab's open chat and new-chat draft are forgotten. */
  const onProjectRemoved = useCallback((groupId: number) => {
    reloadChats();
    setOpenChat((o) => omitKey(o, String(groupId)));
    setChatDrafts((d) => omitKey(d, `new:${groupId}`));
    setNotices((n) => omitKey(n, `new:${groupId}`));
  }, [reloadChats]);

  return {
    screen: {
      tab: host.tab,
      store: chatStore,
      openChatId: shown,
      draft: chatDrafts[key] ?? "",
      notice: notices[key] ?? null,
      showArchived: showArchivedChats,
      onDraft,
      onOpenChat,
      onSend,
      onStop,
      onRetry,
      onUndo,
      onLookUp,
      onOpenStory,
      onRename,
      onArchive,
      onDelete,
      onShowArchived: setShowArchivedChats,
      onSignIn,
      idea: shown === null ? null : ideas[shown] ?? null,
      onPrefill,
      onNotYet,
      onSaveIdea,
      onOpenRoadmap,
    },
    onProjectRemoved,
  };
}
