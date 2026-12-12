import "./chat.css";
import "../notices/notices.css";
import NotificationDetail, { type NotificationDetailProps } from "../notices/NotificationDetail";
import NotificationsList, { type NotificationsListProps } from "../notices/NotificationsList";
import ChatList from "./ChatList";
import Composer from "./ComposerBox";
import Conversation from "./Conversation";
import IdeaTrack from "./IdeaTrack";
import SaveCard, { type SaveInput } from "./SaveCard";
import Welcome from "./Welcome";
import { shortcutState, type IdeaView } from "./idea";
import { headerLabel, type ChatStore } from "./store";
import type { ActionResult } from "./types";

export type ChatScreenProps = {
  tab: "all" | number;
  store: ChatStore;
  openChatId: number | null; // null = a new, unsent chat
  draft: string;
  showArchived: boolean;
  notice?: string | null; // a refused send, shown above the composer
  onDraft(text: string): void;
  onOpenChat(id: number | null): void; // null = ＋ New chat
  onSend(text: string): void;
  onStop(): void;
  onRetry(): void;
  onUndo(messageId: number, index: number): void;
  onLookUp(messageId: number, index: number): void;
  onOpenStory(action: ActionResult): void;
  onRename(id: number, title: string): void;
  onArchive(id: number, archived: boolean): void;
  onDelete(id: number): void;
  onShowArchived(show: boolean): void;
  onSignIn(): void; // Settings → General
  idea: IdeaView | null; // the open chat's idea session
  onPrefill(text: string): void;
  onNotYet(): void;
  onSaveIdea(i: SaveInput): Promise<string | null>;
  onOpenRoadmap(groupId: number): void;
  side: "chats" | "notifications";
  onSide(side: "chats" | "notifications"): void;
  badge: { count: number; tone: "red" | "grey" } | null; // on the Notifications button
  notifications: { list: NotificationsListProps; detail: NotificationDetailProps };
};

export default function ChatScreen(p: ChatScreenProps) {
  const messages = p.openChatId === null ? [] : (p.store.messages[p.openChatId] ?? []);
  const openChat = p.store.chats.find((c) => c.id === p.openChatId);
  const live = p.openChatId === null ? undefined : p.store.live[p.openChatId];
  // A new, unsent chat is General when it is on the All tab (useChat creates it with that group).
  const shortcuts = shortcutState({
    isGeneral: openChat ? openChat.group_id === null : p.openChatId === null && p.tab === "all",
    ideaActive: p.idea?.active ?? false,
    replying: live !== undefined,
  });
  const switcher = (
    <div className="chat-switch">
      <button type="button" className={p.side === "chats" ? "chat-switch-on" : ""} aria-pressed={p.side === "chats"} onClick={() => p.onSide("chats")}>
        Chats
      </button>
      <button type="button" className={p.side === "notifications" ? "chat-switch-on" : ""} aria-pressed={p.side === "notifications"} onClick={() => p.onSide("notifications")}>
        Notifications
        {p.badge && <span className={`chat-badge chat-badge-${p.badge.tone}`}>{p.badge.count}</span>}
      </button>
    </div>
  );
  if (p.side === "notifications") {
    return (
      <div className="chat-screen">
        <div className="chat-left">
          {switcher}
          {/* Keyed by tab, so "Show older" starts folded on every project. */}
          <NotificationsList key={String(p.tab)} {...p.notifications.list} />
        </div>
        <NotificationDetail {...p.notifications.detail} />
      </div>
    );
  }
  return (
    <div className="chat-screen">
      <div className="chat-left">
        {switcher}
        <ChatList
          tab={p.tab}
          store={p.store}
          openChatId={p.openChatId}
          showArchived={p.showArchived}
          onOpenChat={p.onOpenChat}
          onRename={p.onRename}
          onArchive={p.onArchive}
          onDelete={p.onDelete}
          onShowArchived={p.onShowArchived}
        />
      </div>
      <section className="chat-main">
        {p.idea?.active && (
          <IdeaTrack
            title={openChat ? headerLabel(openChat) || "New idea" : "New idea"}
            state={p.idea.state}
            onPick={p.onPrefill}
          />
        )}
        {openChat && !p.idea?.active && <div className="chat-head">{headerLabel(openChat)}</div>}
        {p.openChatId === null || messages.length === 0 ? (
          <Welcome tab={p.tab} onSend={p.onSend} />
        ) : (
          <Conversation
            chatId={p.openChatId}
            messages={messages}
            live={live}
            replying={live !== undefined}
            onRetry={p.onRetry}
            onUndo={p.onUndo}
            onLookUp={p.onLookUp}
            onOpenStory={p.onOpenStory}
            onSignIn={p.onSignIn}
            createdGroup={p.idea?.created_group ?? null}
            onOpenRoadmap={p.onOpenRoadmap}
          />
        )}
        {p.idea?.active && p.idea.card && (
          <SaveCard key={`${p.openChatId}:${p.idea.card.name}:${p.idea.card.checks.join("\n")}`} card={p.idea.card} testFolder={p.idea.test_folder ?? null} onSave={p.onSaveIdea} onNotYet={p.onNotYet} />
        )}
        {p.notice && <div className="alert chat-notice" role="alert">{p.notice}</div>}
        <Composer
          chatKey={p.openChatId}
          draft={p.draft}
          replying={live !== undefined}
          onDraft={p.onDraft}
          onSend={p.onSend}
          onStop={p.onStop}
          above={shortcuts.show ? (
              <div className="chat-shortcuts">
                <button
                  type="button"
                  className="ghost"
                  title={p.idea?.paused ? "Pick up the brainstorm where you left off" : "Start brainstorming a new project"}
                  disabled={!shortcuts.start}
                  onClick={() => p.onSend("$project-start")}
                >
                  $project-start
                </button>
                <button type="button" className="ghost" title="Leave idea mode and keep your progress" disabled={!shortcuts.pause} onClick={() => p.onSend("$project-pause")}>
                  $project-pause
                </button>
                <button type="button" className="ghost" title="Finish the brainstorm and save the project" disabled={!shortcuts.end} onClick={() => p.onSend("$project-end")}>
                  $project-end
                </button>
              </div>
          ) : null}
        />
      </section>
    </div>
  );
}
