import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ask, message } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import "./App.css";
import type {
  ProjectGroupSummary,
  ProjectGroupDetail,
  ProjectConfig,
  BriefEvent,
  AgentEvent,
  JudgeEvent,
  TimelineEvent,
  OrchestrationState,
  QcEvent,
  QcVerdict,
  Story,
  Notices,
  PlayStarted,
  StartStep,
  EngineRoles,
  RoadmapView,
  Row,
  BusySnapshot,
} from "./types";
import RoadmapScreen from "./roadmap/RoadmapScreen";
import { BOARD_RELOAD_MS, loadedRoadmapOf, navMark, withProgress } from "./roadmap/roadmap";
import KanbanView, { storiesDir, componentRootOfStoryFile } from "./shell/KanbanView";
import { runGroup, sessionActive, startBlock } from "./shell/frame/run";
import { ownsHere, claimClears, liveOwnerOf, replayOwner, hereMode, settleLeftRunning, type RunState } from "./shell/runOwner";
import ReportModal from "./shell/ReportModal";
import TimelineEvents from "./timeline/TimelineEvents";
import PullsScreen from "./pulls/PullsScreen";
import type { TimelineView } from "./timeline/events";
import { renderJudgeLine, renderTimelineLine } from "./shell/judgeLines";
import { doneCounts, nextPhrases, phrasesAfterStatus, NEEDS_YOU_POLL_MS, NEEDS_YOU_REFRESH_KINDS, NOTICE_REFRESH_KINDS, sessionEnd, pacingText, waitingEngines, type SessionEnd } from "./shell/runScreen";
import TerminalView, { type Agent } from "./shell/TerminalView";
import EnginePicker from "./shell/EnginePicker";
import ProjectWizard from "./views/ProjectWizard";
import ErrorBoundary from "./ErrorBoundary";
import NewStoryModal from "./modals/NewStoryModal";
import GuidedPlayModal from "./modals/GuidedPlayModal";
import { applyBriefEvent, startBriefRun, stripText, terminalLine, type BriefRun } from "./shell/frame/briefProgress";
import Sidebar from "./shell/frame/Sidebar";
import ProjectTabs from "./shell/frame/ProjectTabs";
import StatusStrip from "./shell/frame/StatusStrip";
import BusyLine from "./shell/frame/BusyLine";
import {
  NO_UPDATE,
  installErrorText,
  onBlockedChange,
  onInstallResult,
  onInstallStart,
  onReady,
  restartBlocked,
  type UpdateReady,
  type UpdateState,
} from "./update/update";
import { applySnapshot } from "./shell/frame/busy";
import StartRefused from "./shell/frame/StartRefused";
import SettingsScreen from "./shell/frame/SettingsScreen";
import ChatScreen from "./chat/ChatScreen";
import { useChat } from "./chat/useChat";
import { answerKey, badgeFor, chosenRow, detailRow, firstChoice, linesFor, mergeNotices, needKeyFor, needsCounts, dismissable, rowKey, rowsFor, unreadIds, type AnswerKind, type ButtonId, type NoticeRow } from "./notices/notices";
import { activate, cycle, hideTab, moveTab, openTab, prune, revealTab, tabAtShortcut, type TabId, type TabsState } from "./shell/frame/tabs";
import { carryOver, effectiveComponent, effectiveNav, effectiveSettingsPart, navDisabledReason, type Nav, type SettingsPart, type TimelineTab } from "./shell/frame/nav";
import { allChips, detailLines, dotCounts, dotTitle, resumeAt, resumeLine, startingText, stepRereads, stripParts, tabDot, type Dot, type ResumeAt, type RunView } from "./shell/frame/strip";
import { meterRows } from "./shell/frame/meters";
import { isTypingTarget, matchShortcut } from "./shell/frame/shortcuts";
import { agentsShown, carriedValues, defaultFrame, frameFromCarry, frameKeys, navToSave, oldActiveId, planLaunch, replayTarget, type Frame, type KeyRead } from "./shell/frame/launch";

type Modal = "wizard" | "newStory" | "guidedPlay" | null;

// "Roles: Orchestrator codex · Munazir claude · …" as the run detail's
// compact "Roles: O codex · M claude · I claude · R codex".
function compactRoles(line: string): string {
  return line
    .replace("Orchestrator ", "O ")
    .replace("Munazir ", "M ")
    .replace("Implementers ", "I ")
    .replace("Reviewers ", "R ");
}

// The Board's phrases on a project that is not running.
const NO_PHRASES: Record<string, string> = {};

// The sidebar meters' clock, while a reading is shown and nothing ticks faster.
const METER_TICK_MS = 60_000;

// Writes one frame key; a failed write only loses that value. App stores
// through its `saveKey`, which writes only once the saved frame was read.
function writeKey(key: string, value: string) {
  void invoke("set_app_state", { key, value }).catch(() => {});
}

// Settles runs left active by Mezkaa's post-run checks (see the agent-progress
// listener). A `checks` event fails `failedRun`, the story's most recent run;
// any other event naming the story, or the session stopping, means its checks
// passed.
function settleChecks(m: Record<string, RunState>, p: JudgeEvent, failedRun?: string): Record<string, RunState> {
  const settled = Object.keys(m).filter((rid) => m[rid].checking && (p.kind === "stopped" || m[rid].storyId === p.story));
  if (settled.length === 0 && !failedRun) return m;
  const next = { ...m };
  for (const rid of settled) next[rid] = { ...m[rid], status: "done", checking: false };
  if (failedRun) next[failedRun] = { ...next[failedRun], status: "error", checking: false };
  return next;
}

const DEFAULT_TIMELINE_VIEW: TimelineView = { run: null, show: "all", ticket: null };

function App() {
  const [groups, setGroups] = useState<ProjectGroupSummary[]>([]);
  // The open project tabs and the active one. `tabs.active` is the one answer
  // to "which project": activeGroupId below is derived from it (null on All).
  // Every change goes through commitTabs; the ref serves async callbacks.
  const [tabs, setTabs] = useState<TabsState>({ open: [], active: "all" });
  const tabsRef = useRef(tabs);
  const activeGroupId: number | null = tabs.active === "all" ? null : tabs.active;
  // The project whose state is loaded (or loading). Set by selectGroup /
  // clearProject before the render, so a late response can tell it is stale.
  const activeGroupRef = useRef<number | null>(activeGroupId);
  activeGroupRef.current = activeGroupId;
  // Set once the launch has settled the frame (read, carried over, or the
  // defaults after a failed read): from then on a changed project list
  // prunes the tabs. Whether frame changes are stored is frameSavesRef.
  const frameReadyRef = useRef(false);
  // Set once the saved frame was read without a failure: only then is any
  // frame key stored. A failed read at launch leaves it false for the whole
  // app session, so the saved frame survives to the next launch.
  const frameSavesRef = useRef(false);
  function saveKey(key: string, value: string) {
    if (frameSavesRef.current) writeKey(key, value);
  }
  // The screen, one for the whole app; Settings is never stored. Every
  // launch opens on Chat (see launch.ts).
  const [nav, setNav] = useState<Nav>("chat");
  const [timelineTab, setTimelineTabRaw] = useState<TimelineTab>("events");
  // Settings opens on General ("mezkaa"); the other part is the selected
  // project's, labelled with its name.
  const [settingsPart, setSettingsPart] = useState<SettingsPart>("mezkaa");
  const [collapsed, setCollapsed] = useState(false);
  // The Board's component per project (a path; read through effectiveComponent).
  const [boardComponent, setBoardComponent] = useState<Record<number, string>>({});
  // The global Engine roles, for the sidebar's meters.
  const [globalRoles, setGlobalRoles] = useState<EngineRoles | null>(null);
  const [activeGroupDetail, setActiveGroupDetail] = useState<ProjectGroupDetail | null>(null);
  const [modal, setModal] = useState<Modal>(null);
  const [configTarget, setConfigTarget] = useState<{ path: string; config: ProjectConfig | null } | null>(null);
  const [kanbanReloadKey, setKanbanReloadKey] = useState(0);
  const [agents, setAgents] = useState<Agent[]>([]);
  // The cells for listeners registered once (the judge `stopped` settle).
  const agentsRef = useRef(agents);
  agentsRef.current = agents;
  // The installed engines; null until first loaded (a Run from a card, or the Roadmap screen).
  const [availableEngines, setAvailableEngines] = useState<string[] | null>(null);
  const [briefLog, setBriefLog] = useState<string[]>([]);
  const playingRef = useRef(false);
  const [playing, setPlaying] = useState(false);
  // The project `play` was called for, for as long as `playing` is true: the
  // run's project before the state snapshot names it (see runGroupId).
  const [playingGroup, setPlayingGroup] = useState<number | null>(null);
  // The one project the Agents content (cells, their logs, the run log, the brief's
  // output) and the card phrases belong to: the one whose session, manual
  // story run or brief generation last started. Set only by claimAgents; null until
  // something is claimed. The ref serves callbacks that outlive a render.
  const [agentsOwner, setAgentsOwner] = useState<number | null>(null);
  const agentsOwnerRef = useRef<number | null>(null);
  // Reasons the last Play/Guided Play refused to start (one per line): the red
  // "Run didn't start" line under the strip, and the Guided Play picker. They
  // belong to the active tab and are cleared when it changes.
  const [startErrors, setStartErrors] = useState<string[]>([]);
  // Every project's Notifications (`list_notices`): the needs counts of the
  // strip, the dots, the chips and the badges all come from here.
  const [notices, setNotices] = useState<Record<number, Notices>>({});
  // The Chat screen's left side, and the chosen notification per tab (keyed
  // by String(tab)). Not saved: every launch opens on Chats.
  const [chatSide, setChatSide] = useState<"chats" | "notifications">("chats");
  const [chosenNotice, setChosenNotice] = useState<Record<string, string | null>>({});
  // The result lines of answers, per notice (answerKey), oldest first; and
  // whether an answer or a Start again is being carried out.
  const [answerLines, setAnswerLines] = useState<Record<string, string[]>>({});
  const [answerBusy, setAnswerBusy] = useState(false);
  // A notification's report (Open report / Open summary), of its own project.
  const [noticeReport, setNoticeReport] = useState<{ groupId: number; path: string } | null>(null);
  // The active group's newest session's `session_end` and the board's
  // done/total counts. Both describe activeGroupId only (see refreshNeedsYou).
  const [sessionEnded, setSessionEnded] = useState<SessionEnd | null>(null);
  const [boardCounts, setBoardCounts] = useState({ done: 0, total: 0 });
  // When the current run was started (▶, or its `started` event), for the
  // strip's run detail. Run-bound: a project switch keeps it (the detail
  // shows only where runHere). Unknown after a reload.
  const [runStartedMs, setRunStartedMs] = useState<number | null>(null);
  // Each story's phrase for its Working card, from its latest judge-progress
  // event; cleared when a session starts.
  const [cardPhrases, setCardPhrases] = useState<Record<string, string>>({});
  const [briefStatus, setBriefStatus] = useState<string>("");
  const [initing, setIniting] = useState(false);
  // The brief being generated now (its stage and timing); the listener reads it through the ref.
  const [briefRun, setBriefRun] = useState<BriefRun | null>(null);
  const briefRunRef = useRef<BriefRun | null>(null);
  const [agentLogs, setAgentLogs] = useState<Record<string, string[]>>({});
  // Per-run terminal state keyed by run_id. Updated by the agent-progress
  // listener even before a cell with that runId exists, so a done/error that
  // races ahead of cell creation (start_agent_run runs on a background thread)
  // is never dropped — it is merged into the cell once it appears.
  const [runState, setRunState] = useState<Record<string, RunState>>({});
  // Set once per launch, before the crash auto-resume starts a run, so a
  // strict-mode double effect or a re-render can never start it twice.
  const crashResumeRef = useRef(false);
  // The launch sequence runs once, even under strict mode's double effect.
  const launchedRef = useRef(false);
  // Runs whose cell the user closed: their late events (e.g. check lines) are
  // dropped so the cell is not reopened.
  const closedRunsRef = useRef<Set<string>>(new Set());
  // Each story's most recent run_id, for a `checks` failure to land on.
  const lastRunByStoryRef = useRef<Record<string, string>>({});
  // Runs started by a card's Run (not the session's): a session stopping
  // leaves them running until their own done/error (see settleLeftRunning).
  const manualRunsRef = useRef<Set<string>>(new Set());
  const [runStory, setRunStory] = useState<{ path: string; id: string } | null>(null);
  const [orch, setOrchRaw] = useState<OrchestrationState | null>(null);
  const [startStep, setStartStep] = useState<StartStep | null>(null);
  // The snapshot for the `start-progress` listener, registered once.
  const orchRef = useRef(orch);
  orchRef.current = orch;
  // Set once a step of the current Start re-read a stale snapshot (see
  // stepRereads); cleared when the Start ends, or when the read failed.
  const stepReadRef = useRef(false);
  // The crash auto-resume's Start is in flight: when the cut-off run was last
  // seen, for the line under the strip (see resumeAt, resumeLine). Null otherwise.
  const [resuming, setResuming] = useState<ResumeAt | null>(null);
  // Every fetched state keeps the start step in step: a preparing state with a
  // step sets it, any other state clears it.
  const setOrch = useCallback((s: OrchestrationState | null) => {
    setOrchRaw(s);
    if (s && s.mode === "preparing") { if (s.step) setStartStep(s.step); }
    else if (s) setStartStep(null);
  }, []);
  // Make `groupId` the Agents content's owner. Called BEFORE the command that
  // starts its session, manual run or brief generation, so none of that run's own events
  // can be cleared. A different previous owner's content goes first: its
  // cells, their logs, the per-run state, the run log and the card phrases.
  const clearAgentsContent = useCallback(() => {
    setAgents([]);
    setAgentLogs({});
    setRunState({});
    lastRunByStoryRef.current = {};
    manualRunsRef.current = new Set();
    setBriefLog([]);
    setCardPhrases({});
  }, []);
  const claimAgents = useCallback((groupId: number) => {
    const prev = agentsOwnerRef.current;
    if (prev === groupId) return;
    if (claimClears(prev, groupId)) clearAgentsContent();
    agentsOwnerRef.current = groupId;
    setAgentsOwner(groupId);
  }, [clearAgentsContent]);
  // Current time, ticking each second only while something on screen counts it.
  const [nowMs, setNowMs] = useState(() => Date.now());
  // This session's engine roles, compacted from Start's "Roles: …" line.
  const [rolesLine, setRolesLine] = useState<string | null>(null);
  const [qcPhases, setQcPhases] = useState<QcEvent[]>([]);
  const [qcVerdict, setQcVerdict] = useState<QcVerdict | null>(null);
  // The story qcPhases/qcVerdict describe. QC runs in the background, so results
  // must stay pinned to their own story rather than to whatever is selected when
  // they land.
  const [qcStoryPath, setQcStoryPath] = useState<string | null>(null);
  const [verifyingStoryPath, setVerifyingStoryPath] = useState<string | null>(null);
  // Mirrors qcStoryPath for the qc-progress listener, which is registered once
  // and would otherwise close over a stale value.
  const qcStoryRef = useRef<string | null>(null);

  // The active project's detail, only once it is that project's (a switch
  // leaves the old one in state until the new one loads).
  const groupDetail = activeGroupDetail && activeGroupDetail.summary.id === activeGroupId ? activeGroupDetail : null;
  const componentPaths = useMemo(() => (groupDetail?.components ?? []).map((c) => c.path), [groupDetail]);
  // The Board's component: the project's only one, else the stored choice
  // while it is still one of the project's components, else null (All
  // components). Everything that needs "the component" reads this.
  const activeComponentPath = effectiveComponent(componentPaths, activeGroupId != null ? boardComponent[activeGroupId] ?? null : null);
  // The screen shown: a screen the tab cannot show falls back to Chat.
  const screen = effectiveNav(nav, tabs.active);

  // Bumped when a run reports a PR opened or failed; the Pull requests screen reloads its local list.
  const [pullsReload, setPullsReload] = useState(0);
  // A pr_comments notice's jump: the feature whose card the Pull requests screen scrolls to once.
  const [pullsFocus, setPullsFocus] = useState<string | null>(null);
  // A created ticket's "Open": the Board shows this story's panel once, then clears it.
  const [storyToOpen, setStoryToOpen] = useState<{ story_file: string; story_id: string } | null>(null);
  // Each project's Timeline → Events view (run, Show, Ticket); not saved.
  const [timelineViews, setTimelineViews] = useState<Record<number, TimelineView>>({});
  // Each project's Roadmap (`roadmap_get`): loaded when its tab is first shown and again on
  // `roadmap-changed`, after a Board change and on a return to the Roadmap screen;
  // `roadmap-progress` merges its rows and live lines in. Only the newest load
  // per project lands; a failed one keeps the view shown and says why.
  const [roadmaps, setRoadmaps] = useState<Record<number, RoadmapView>>({});
  const [roadmapErrors, setRoadmapErrors] = useState<Record<number, string | null>>({});
  const roadmapsRef = useRef(roadmaps);
  roadmapsRef.current = roadmaps;
  const roadmapSeq = useRef<Record<number, number>>({});
  const loadRoadmap = useCallback((gid: number) => {
    const mine = (roadmapSeq.current[gid] ?? 0) + 1;
    roadmapSeq.current[gid] = mine;
    invoke<RoadmapView>("roadmap_get", { groupId: gid }).then(
      (v) => {
        if (roadmapSeq.current[gid] !== mine) return;
        setRoadmaps((m) => ({ ...m, [gid]: v }));
        setRoadmapErrors((m) => ({ ...m, [gid]: null }));
      },
      (e) => { if (roadmapSeq.current[gid] === mine) setRoadmapErrors((m) => ({ ...m, [gid]: String(e) })); },
    );
  }, []);
  // Chat with Mohawer: its store, open chats, drafts and handlers. App owns
  // them through this hook (called once, here); the handlers reach the frame
  // through these functions.
  const chat = useChat({
    tab: tabs.active,
    onChatScreen: screen === "chat",
    goTab,
    changeNav,
    setSettingsPart,
    pickBoardComponent: pickComponentFor,
    // The kanbanReloadKey effect below also refreshes the notices and the counts.
    onBoardChanged: () => setKanbanReloadKey((k) => k + 1),
    onTurnEnded: () => { void invoke<OrchestrationState>("get_orchestration_state").then(setOrch).catch(() => {}); },
    openStoryOnBoard: (a) => setStoryToOpen({ story_file: a.story_file, story_id: a.story_id }),
    onIdeaSaved: () => { void refreshGroups(); },
  });

  // The project list. After the saved frame is read, a changed list prunes
  // the tabs (a removed project's tab goes; a neighbour or All becomes active).
  async function refreshGroups(): Promise<ProjectGroupSummary[] | null> {
    let list: ProjectGroupSummary[];
    try {
      list = await invoke<ProjectGroupSummary[]>("list_project_groups");
    } catch { return null; /* registry unavailable — keep what is shown */ }
    setGroups(list);
    if (frameReadyRef.current) {
      const cur = tabsRef.current;
      const next = prune(cur, list.map((g) => g.id));
      if (next.active !== cur.active || next.open.length !== cur.open.length) commitTabs(next);
    }
    return list;
  }

  // The one way the tabs change: store them, and when the active tab changed,
  // load the new project (or clear it on All) the way a click does.
  function commitTabs(next: TabsState) {
    const prev = tabsRef.current;
    tabsRef.current = next;
    setTabs(next);
    if (frameReadyRef.current) {
      saveKey("open_tabs", JSON.stringify(next.open));
      saveKey("active_tab", String(next.active));
    }
    if (prev.active !== next.active) {
      // The old project's open config and its dialogs never show under the new one.
      setConfigTarget(null);
      setModal((m) => (m === "guidedPlay" || m === "newStory" ? null : m));
      if (next.active === "all") clearProject();
      else void selectGroup(next.active);
    }
  }

  // Go to a tab: a project's is reopened if hidden, then activated.
  function goTab(id: TabId) {
    const cur = tabsRef.current;
    commitTabs(id === "all" ? activate(cur, "all") : openTab(cur, id));
  }

  function changeNav(n: Nav) {
    setNav(n);
    const v = navToSave(n);
    if (v) saveKey("nav", v);
  }

  function changeTimelineTab(t: TimelineTab) {
    setTimelineTabRaw(t);
    saveKey("timeline_tab", t);
  }

  function toggleCollapsed() {
    const next = !collapsed;
    setCollapsed(next);
    saveKey("sidebar_collapsed", next ? "1" : "0");
  }

  // The Board's component of project `groupId`: one component, or null for All.
  function pickComponentFor(groupId: number, path: string | null) {
    const next = { ...boardComponent };
    if (path) next[groupId] = path;
    else delete next[groupId];
    setBoardComponent(next);
    saveKey("board_component", JSON.stringify(next));
  }

  // The Board's picker: one component of the active project, or null for All.
  function pickComponent(path: string | null) {
    if (activeGroupId == null) return;
    pickComponentFor(activeGroupId, path);
  }

  // Load project `id` (today's selection). A different project drops the old
  // one's start errors and run state first; the same id only refreshes its detail (for
  // its has_brief / has_config marks). A response for a project that is no
  // longer active is dropped.
  async function selectGroup(id: number) {
    if (id !== activeGroupRef.current) {
      setStartErrors([]);
      setSessionEnded(null);
      setBoardCounts({ done: 0, total: 0 });
    }
    activeGroupRef.current = id;
    try {
      const detail = await invoke<ProjectGroupDetail>("get_project_group", { id });
      if (activeGroupRef.current === id) setActiveGroupDetail(detail);
    } catch { if (activeGroupRef.current === id) setActiveGroupDetail(null); }
  }

  // All is active: no project, cleared the way removing the active one does.
  // runStartedMs is the run's, not the project's, and stays.
  function clearProject() {
    activeGroupRef.current = null;
    setActiveGroupDetail(null);
    setStartErrors([]);
    setSessionEnded(null);
    setBoardCounts({ done: 0, total: 0 });
  }

  // Remove a project from Mezkaa's list (files stay on disk). The Rust command
  // refuses while anything runs, so the UI only confirms, resets its own state
  // and refreshes the list, which prunes the project's tab (refreshGroups).
  async function removeGroup(id: number, name: string) {
    const ok = await ask(
      `Remove "${name}" from Mezkaa? Its folders, stories and branches stay on disk. You can add it back with + New Project.`,
      { title: "Remove project", kind: "warning", okLabel: "Remove", cancelLabel: "Cancel" },
    );
    if (!ok) return;
    try {
      await invoke("remove_project_group", { id });
    } catch (err) {
      await message(String(err), { title: "Remove project", kind: "error" });
      return;
    }
    if (id === activeGroupRef.current) {
      setConfigTarget(null);
      setRunStartedMs(null);
      setModal((m) => (m === "guidedPlay" || m === "newStory" ? null : m));
    }
    // Its Agents content has no tab left to show on: it goes, and nobody owns
    // the screen until the next start (a stale "running" cell could otherwise
    // block every project with no way to close it).
    if (agentsOwnerRef.current === id) {
      clearAgentsContent();
      agentsOwnerRef.current = null;
      setAgentsOwner(null);
    }
    if (id in boardComponent) {
      const next = { ...boardComponent };
      delete next[id];
      setBoardComponent(next);
      saveKey("board_component", JSON.stringify(next));
    }
    // Its chats come back archived, without a project.
    chat.onProjectRemoved(id);
    await refreshGroups();
  }

  // Settings → the project's part → Open config (stays on the Settings screen).
  async function openComponentConfig(path: string) {
    let config: ProjectConfig | null = null;
    try { config = await invoke<ProjectConfig>("read_project_config", { rootPath: path }); } catch { /* unconfigured */ }
    setConfigTarget({ path, config });
  }

  async function runInit(pathOverride?: string) {
    // Only honor a genuine string override; guards against an event object
    // leaking in when wired directly to an onClick handler.
    const target = typeof pathOverride === "string" ? pathOverride : activeComponentPath;
    const gid = activeGroupId;
    if (!target || gid == null || blockedStart != null || initing) return;
    // The brief's output goes to the Agents content, which this project now owns.
    claimAgents(gid);
    setIniting(true);
    const run = startBriefRun(target, Date.now());
    briefRunRef.current = run;
    setBriefRun(run);
    setBriefLog([]);
    setBriefStatus("starting…");
    changeNav("timeline");
    changeTimelineTab("agents");
    try {
      await invoke<string>("init_component_brief", { rootPath: target });
      setBriefStatus("brief ready");
      if (activeGroupRef.current === gid) void selectGroup(gid); // refresh has_brief marks
    } catch (err) {
      const msg = `brief failed: ${String(err)}`;
      setBriefStatus(msg);
      // Also surface it in the terminal panel — otherwise a failed stage just
      // freezes on its last streamed line with no visible failure marker.
      setBriefLog((prev) => [...prev, `❌  ${msg}`]);
    } finally {
      briefRunRef.current = null;
      setBriefRun(null);
      setIniting(false);
    }
  }

  async function play(groupId: number, storyIds: string[] | null): Promise<boolean> {
    // Another project's session or live run: starting here would also take
    // its Agents content away.
    if (groupId !== activeGroupId || playingRef.current || blockedStart != null) return false;
    playingRef.current = true;
    setPlaying(true);
    setPlayingGroup(groupId);
    // Before play_run: it streams this session's first lines before it returns.
    claimAgents(groupId);
    setBriefLog([]);
    // The previous session's end must not hide "Running" while this one starts.
    setSessionEnded(null);
    setRunStartedMs(Date.now());
    try {
      const r = await invoke<PlayStarted>("play_run", { groupId, storyIds });
      // Start errors are the active project's: touch them only if that is
      // still the project this start was for.
      if (ownsHere(groupId, activeGroupRef.current)) setStartErrors([]);
      setBriefStatus(
        r.added.length > 0
          ? `Also running ${r.added.join(", ")} (needed by your selection)`
          : ""
      );
      await onAutopilotStarted();
      return true;
    } catch (e) {
      const lines = String(e).split("\n").map((l) => l.trim()).filter(Boolean);
      // Shown in the red line under the strip (and the Guided Play picker),
      // and only under the project the start was for.
      if (ownsHere(groupId, activeGroupRef.current)) setStartErrors(lines);
      setBriefStatus("");
      // Nothing started: show the last session's end again.
      refreshNeedsYouRef.current();
      return false;
    } finally {
      playingRef.current = false;
      setPlaying(false);
      setPlayingGroup(null);
      setStartStep(null);
      setOrch(await invoke<OrchestrationState>("get_orchestration_state").catch(() => null));
    }
  }

  function openGuidedPlay(groupId: number) {
    if (groupId !== activeGroupId) return;
    setModal("guidedPlay");
  }

  // A started run is followed on the Board (its cards' phrases); the raw log
  // stays behind Timeline → Agents.
  async function onAutopilotStarted() {
    setModal(null);
    changeNav("board");
    setOrch(await invoke<OrchestrationState>("get_orchestration_state").catch(() => null));
  }

  async function stopAutopilot() {
    try { await invoke("stop_orchestration"); } catch { /* ignore */ }
    setOrch(await invoke<OrchestrationState>("get_orchestration_state").catch(() => null));
  }

  // Run visual QC for one story against its first design frame. Resets the
  // phase log / verdict from any prior run before starting a new one.
  async function verifyStory(story: Story) {
    if (!activeComponentPath) return;
    const frame = story.design?.frames[0]?.name;
    if (!frame) return;
    setQcPhases([]);
    setQcVerdict(null);
    setQcStoryPath(story.file);
    qcStoryRef.current = story.file;
    setVerifyingStoryPath(story.file);
    try {
      await invoke("qc_verify", {
        componentRoot: activeComponentPath,
        storyPath: story.file,
        frame,
      });
    } catch (err) {
      setQcPhases((prev) => [...prev, { phase: "error", message: String(err), story_path: story.file }]);
      setVerifyingStoryPath((cur) => (cur === story.file ? null : cur));
    }
  }

  // Stream brief-progress events (log lines into the terminal, stage updates into the strip's notice).
  useEffect(() => {
    const un = listen<BriefEvent>("brief-progress", (e) => {
      const p = e.payload;
      if (p.status === "log") {
        setBriefLog((prev) => [...prev, p.message]);
      } else {
        setBriefStatus(`${p.stage} ${p.status} — ${p.engine}${p.model ? ` (${p.model})` : ""}`);
        const cur = briefRunRef.current;
        if (cur && p.path === cur.path) {
          const now = Date.now();
          const line = terminalLine(p, cur, now, new Date(now).toLocaleTimeString("en-GB", { hour12: false }));
          const next = applyBriefEvent(cur, p, now);
          briefRunRef.current = next;
          setBriefRun(next);
          if (line) setBriefLog((prev) => [...prev, line]);
        }
      }
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // Stream per-run agent-progress: logs (and any error text) into the run's
  // transcript buffer; done/error into the per-run terminal-state map (keyed by
  // run_id, so it is never dropped even if it beats cell creation); status
  // events refresh the Kanban.
  useEffect(() => {
    const un = listen<AgentEvent>("agent-progress", (e) => {
      const p = e.payload;
      if (p.run_id && closedRunsRef.current.has(p.run_id)) {
        // A closed cell stays closed; only its Kanban refresh (and card phrase) still matter.
        if (p.kind === "status") {
          setKanbanReloadKey((k) => k + 1);
          setCardPhrases((m) => phrasesAfterStatus(m, p.story_id, p.story_status));
        }
        return;
      }
      if (p.run_id) lastRunByStoryRef.current[p.story_id] = p.run_id;
      // Open a terminal window on first sight of a run_id. Autopilot-dispatched
      // runs (author/review/fix/QC) have no cell otherwise — only the manual "Run
      // story" path pre-creates one — so their streamed logs would buffer into
      // agentLogs[run_id] with nothing on screen referencing them. Deduped by
      // run_id, so it's a no-op once a cell (manual or auto) already exists.
      if (p.run_id) {
        setAgents((prev) =>
          prev.some((a) => a.runId === p.run_id)
            ? prev
            : [
                ...prev,
                {
                  id: prev.reduce((mx, a) => Math.max(mx, a.id), 0) + 1,
                  engine: p.engine,
                  title: p.story_id,
                  status: "running",
                  runId: p.run_id,
                  storyId: p.story_id,
                },
              ]
        );
      }
      if (p.kind === "log") {
        setAgentLogs((m) => ({ ...m, [p.run_id]: [...(m[p.run_id] ?? []), p.message ?? ""] }));
        // Mezkaa's build/test checks stream after the engine's `done`: the cell
        // is active again until the Judge settles it (see settleChecks).
        setRunState((m) =>
          m[p.run_id]?.status === "done"
            ? { ...m, [p.run_id]: { ...m[p.run_id], status: "running", checking: true, storyId: p.story_id } }
            : m
        );
        return;
      }
      if (p.kind === "status") {
        setKanbanReloadKey((k) => k + 1);
        // A story leaving the Working column loses its phrase.
        setCardPhrases((m) => phrasesAfterStatus(m, p.story_id, p.story_status));
        return;
      }
      if (p.kind === "done") {
        setRunState((m) => ({
          ...m,
          [p.run_id]: { status: "done", branch: p.branch, filesChanged: p.files_changed },
        }));
      } else if (p.kind === "error") {
        // Surface the failure reason in the run's transcript so the user can see
        // why it failed, not just that it did.
        if (p.error) {
          setAgentLogs((m) => ({ ...m, [p.run_id]: [...(m[p.run_id] ?? []), `⚠ error: ${p.error}`] }));
        }
        setRunState((m) => ({ ...m, [p.run_id]: { status: "error" } }));
      }
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // The app-wide working line: the list on mount, then every `busy-changed`. Snapshots can
  // arrive out of order, so each goes through `applySnapshot` (the highest `seq` wins).
  const [busy, setBusy] = useState<BusySnapshot | null>(null);
  useEffect(() => {
    const take = (n: BusySnapshot) => setBusy((cur) => applySnapshot(cur, n));
    const un = listen<BusySnapshot>("busy-changed", (e) => take(e.payload));
    // Listener first, list after: an event cannot slip between the two.
    // A failed list is ignored: the line is cosmetic and the next event repairs it.
    void un.then(() => invoke<BusySnapshot>("busy_list").then(take).catch(() => {}));
    return () => { void un.then((f) => f()); };
  }, []);

  // A downloaded update: the list on mount, then every `update-ready`. One state for the ready update, the
  // install error and the install under way; a failed install keeps the update and shows why.
  const [update, setUpdate] = useState<UpdateState>(NO_UPDATE);
  useEffect(() => {
    const un = listen<UpdateReady>("update-ready", (e) => setUpdate((s) => onReady(s, e.payload)));
    void un.then(() => invoke<UpdateReady | null>("update_status").then((u) => { if (u) setUpdate((s) => onReady(s, u)); }).catch(() => {}));
    return () => { void un.then((f) => f()); };
  }, []);
  const installUpdate = () => {
    setUpdate(onInstallStart);
    invoke("update_install").then(
      () => setUpdate((s) => onInstallResult(s, { ok: true })),
      (e) => setUpdate((s) => onInstallResult(s, { ok: false, error: installErrorText(e) })),
    );
  };
  // Why Restart waits now; when the work ends, a shown error (often that very wait) is stale and goes.
  const updateBlocked = restartBlocked(busy?.jobs ?? [], orch?.mode ?? null);
  const updateBlockedRef = useRef(updateBlocked);
  useEffect(() => {
    const was = updateBlockedRef.current;
    updateBlockedRef.current = updateBlocked;
    setUpdate((s) => onBlockedChange(s, was, updateBlocked));
  }, [updateBlocked]);

  // The core says a project's feedback changed (a check, a Send, a round's end): the Pull requests screen reloads.
  // A Send writes a ticket and a dropped round frees one, so the Board, the notices and "X of Y done" follow too.
  useEffect(() => {
    const un = listen<{ group_id: number }>("feedback-changed", () => {
      setPullsReload((n) => n + 1);
      setKanbanReloadKey((n) => n + 1);
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // A project's Roadmap: once when its tab is first shown (a failed load is tried at the next
  // show), then on every `roadmap-changed`; the progress merges in without a load.
  useEffect(() => {
    if (activeGroupId != null && roadmapsRef.current[activeGroupId] === undefined) loadRoadmap(activeGroupId);
  }, [activeGroupId, loadRoadmap]);
  useEffect(() => {
    const un = listen<{ group_id: number }>("roadmap-changed", (e) => {
      loadRoadmap(e.payload.group_id);
      refreshNoticesRef.current();
    });
    return () => { void un.then((f) => f()); };
  }, [loadRoadmap]);
  const skipDebouncedRoadmap = useRef(false);
  // An approval put tickets on the Board: it reloads, with the notices and the counts.
  useEffect(() => {
    const un = listen<{ group_id: number }>("board-changed", (e) => {
      // A feature's Board state follows its tickets (spec §8.5): a loaded roadmap reloads now, and
      // the debounced reload the bump below would start is skipped (one load, not two).
      if (roadmapsRef.current[e.payload.group_id] !== undefined) {
        if (e.payload.group_id === activeGroupRef.current) skipDebouncedRoadmap.current = true;
        loadRoadmap(e.payload.group_id);
      }
      setKanbanReloadKey((n) => n + 1);
    });
    return () => { void un.then((f) => f()); };
  }, [loadRoadmap]);
  // A feature's Board state follows its tickets (spec §8.5): any Board change (a run's move, an
  // answer, a feedback round, a chat action) reloads the active project's loaded roadmap, once
  // the burst settles. Skips the mount.
  const roadmapSeenKey = useRef(kanbanReloadKey);
  useEffect(() => {
    if (roadmapSeenKey.current === kanbanReloadKey) return;
    roadmapSeenKey.current = kanbanReloadKey;
    if (skipDebouncedRoadmap.current) {
      skipDebouncedRoadmap.current = false;
      return;
    }
    const gid = loadedRoadmapOf(activeGroupRef.current, roadmapsRef.current);
    if (gid === null) return;
    const t = window.setTimeout(() => {
      // The project may have changed during the wait: load only when it is still the active one.
      if (activeGroupRef.current === gid) loadRoadmap(gid);
    }, BOARD_RELOAD_MS);
    return () => window.clearTimeout(t);
  }, [kanbanReloadKey, loadRoadmap]);
  // Coming back to the Roadmap screen reloads it too: a hand move on the Board or a deleted
  // ticket tells nothing on its own.
  useEffect(() => {
    if (screen !== "roadmap") return;
    const gid = loadedRoadmapOf(activeGroupId, roadmapsRef.current);
    if (gid !== null) loadRoadmap(gid);
  }, [screen, activeGroupId, loadRoadmap]);
  useEffect(() => {
    const un = listen<{ group_id: number; rows: Row[]; lines: [number, string][]; job?: string }>("roadmap-progress", (e) => {
      const p = e.payload;
      setRoadmaps((m) => (m[p.group_id] ? { ...m, [p.group_id]: withProgress(m[p.group_id], p.rows, p.lines, p.job) } : m));
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // Stream the Judge's decision log into the Main Terminal, and keep a compact
  // session snapshot (running/queued/spend) for the strip.
  useEffect(() => {
    const un = listen<JudgeEvent>("judge-progress", (e) => {
      const p = e.payload;
      const line = renderJudgeLine(p);
      if (line) setBriefLog((prev) => [...prev, line]);
      if (p.kind === "started") {
        setRolesLine(null);
        setSessionEnded(null);
        setRunStartedMs(Date.now());
        setStartStep(null);
      }
      if (p.kind === "pr_opened" || p.kind === "pr_failed") setPullsReload((n) => n + 1);
      if (p.kind === "preflight" && p.reason?.startsWith("ℹ Roles: ")) setRolesLine(compactRoles(p.reason.slice(2)));
      setCardPhrases((m) => nextPhrases(m, p));
      if (p.story || p.kind === "stopped") {
        const last = p.kind === "checks" && p.story ? lastRunByStoryRef.current[p.story] : undefined;
        const failedRun = last && !closedRunsRef.current.has(last) ? last : undefined;
        setRunState((m) => settleChecks(m, p, failedRun));
      }
      // The session is over: no cell may stay running (see settleLeftRunning).
      // Runs after settleChecks, which has already settled the checking ones.
      if (p.kind === "stopped") setRunState((m) => settleLeftRunning(m, agentsRef.current, manualRunsRef.current));
      void invoke<OrchestrationState>("get_orchestration_state").then(setOrch).catch(() => {});
      // The needs (and with them the notices) after session events; the
      // notices alone after the other kinds that write one.
      if (NEEDS_YOU_REFRESH_KINDS.includes(p.kind)) refreshNeedsYouRef.current();
      else if (NOTICE_REFRESH_KINDS.includes(p.kind)) refreshNoticesRef.current();
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // The run's activity changed (the strip's icon): the snapshot holds it.
  useEffect(() => {
    const un = listen("activity-changed", () => {
      void invoke<OrchestrationState>("get_orchestration_state").then(setOrch).catch(() => {});
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // Start's current step, pushed while it prepares.
  useEffect(() => {
    const un = listen<StartStep | null>("start-progress", (e) => {
      if (e.payload) {
        setStartStep(e.payload);
        // A Start the UI did not begin (the crash auto-resume) leaves the
        // snapshot "stopped": read it once, so the strip shows the Start's
        // step line, its timer and Stop, whoever began it.
        if (stepRereads(orchRef.current?.mode, stepReadRef.current)) {
          stepReadRef.current = true;
          void invoke<OrchestrationState>("get_orchestration_state").then(setOrch).catch(() => { stepReadRef.current = false; });
        }
      } else {
        stepReadRef.current = false;
        setStartStep(null);
        void invoke<OrchestrationState>("get_orchestration_state").then(setOrch).catch(() => {});
      }
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // The clock ticks each second only while a step timer or a usage-limit
  // reset time is on screen; the interval is cleared as soon as neither is.
  const startingNow = playing || orch?.mode === "preparing" || startStep != null;
  const waiting = (orch?.mode === "running" || orch?.mode === "halting") && waitingEngines(orch?.pacing, nowMs).length > 0;
  const clockOn = startingNow || waiting || briefRun != null;
  useEffect(() => {
    if (!clockOn) return;
    setNowMs(Date.now());
    const t = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [clockOn]);

  // The sidebar's usage meters, and their own slow clock: once a minute while
  // a meter shows a reading (so it drops out when its window resets).
  const meters = meterRows(globalRoles, orch?.usage ?? [], orch?.pacing ?? [], nowMs);
  const meterLive = meters.some((m) => m.percent !== null);
  useEffect(() => {
    if (clockOn || !meterLive) return;
    setNowMs(Date.now());
    const t = window.setInterval(() => setNowMs(Date.now()), METER_TICK_MS);
    return () => window.clearInterval(t);
  }, [clockOn, meterLive]);

  // The global Engine roles: on launch and whenever Settings is left.
  const refreshRoles = useCallback(() => {
    void invoke<EngineRoles>("get_engine_roles").then(setGlobalRoles).catch(() => {});
  }, []);
  useEffect(() => { refreshRoles(); }, [refreshRoles]);
  const lastScreen = useRef(screen);
  useEffect(() => {
    if (lastScreen.current === "settings" && screen !== "settings") refreshRoles();
    lastScreen.current = screen;
  }, [screen, refreshRoles]);

  // The strip and the Notifications: every project's notices, the active
  // group's newest session's end, and the board's done/total over every
  // component of the group (the run's unit). Fetched on group select, on
  // judge-progress session events, when a story's status changes, and every
  // NEEDS_YOU_POLL_MS. A response that lands after the user switched groups
  // is dropped.
  //
  // The notices and the timeline need only the group id, so they never wait
  // for the group's detail (a failed `get_project_group` must not hide real
  // items). Only the counts need its paths: selecting a group fetches the
  // first two once on the id, and the counts once when the paths are known.
  //
  // The group's component paths once its detail has loaded (null before), as
  // a string so a re-fetched but unchanged detail does not count again.
  const groupPathsKey = groupDetail ? componentPaths.join("\n") : null;
  const groupPathsRef = useRef(groupPathsKey);
  groupPathsRef.current = groupPathsKey;
  // The board's done/total for `gid`; nothing until its paths are known.
  const refreshBoardCounts = useCallback((gid: number) => {
    const key = groupPathsRef.current;
    if (key == null) return;
    const paths = key === "" ? [] : key.split("\n");
    void Promise.allSettled(paths.map((p) => invoke<Story[]>("parse_stories", { dir: storiesDir(p) })))
      .then((results) => {
        if (activeGroupRef.current !== gid) return;
        const stories = results.flatMap((r) => (r.status === "fulfilled" ? r.value : []));
        setBoardCounts(doneCounts(stories));
      });
  }, []);
  // Every project's Notifications, for the counts, the dots, the chips and
  // the badges. Only the newest fetch may land; a project whose call failed
  // (its folder is gone) keeps its previous entry (mergeNotices).
  const groupsRef = useRef(groups);
  groupsRef.current = groups;
  const noticesSeq = useRef(0);
  const refreshNotices = useCallback(() => {
    const mine = ++noticesSeq.current;
    const all = groupsRef.current;
    void Promise.allSettled(all.map((g) => invoke<Notices>("list_notices", { groupId: g.id })))
      .then((results) => {
        if (mine !== noticesSeq.current) return;
        setNotices((prev) => mergeNotices(prev, all.map((g) => g.id), results));
      });
  }, []);
  const refreshNoticesRef = useRef(refreshNotices);
  refreshNoticesRef.current = refreshNotices;
  // The group list loaded or changed: every project once.
  useEffect(() => { refreshNotices(); }, [groups, refreshNotices]);
  // Every project's notices, and the newest session's end for the active group.
  const refreshAttention = useCallback(() => {
    const gid = activeGroupId;
    refreshNotices();
    if (gid == null) { setSessionEnded(null); setBoardCounts({ done: 0, total: 0 }); return; }
    void invoke<TimelineEvent[]>("read_timeline", { groupId: gid, session: null })
      .then((events) => { if (activeGroupRef.current === gid) setSessionEnded(sessionEnd(events)); })
      .catch(() => {});
  }, [activeGroupId, refreshNotices]);
  // Every refresh but the group-select one: all three at once.
  const refreshNeedsYou = useCallback(() => {
    refreshAttention();
    if (activeGroupId != null) refreshBoardCounts(activeGroupId);
  }, [refreshAttention, refreshBoardCounts, activeGroupId]);
  const refreshNeedsYouRef = useRef(refreshNeedsYou);
  refreshNeedsYouRef.current = refreshNeedsYou;
  // Group select (and mount): the notices and the timeline once, then the poll.
  // On a switch the paths still belong to the old group (null here), so the
  // counts wait for the effect below.
  useEffect(() => {
    refreshAttention();
    const t = window.setInterval(() => refreshNeedsYouRef.current(), NEEDS_YOU_POLL_MS);
    return () => window.clearInterval(t);
  }, [refreshAttention]);
  // The group's paths became known (or changed): count its board once.
  useEffect(() => {
    if (groupPathsKey != null && activeGroupRef.current != null) refreshBoardCounts(activeGroupRef.current);
  }, [groupPathsKey, refreshBoardCounts]);
  // A story moved column: "X of Y done" follows the board. Skips the mount,
  // which the effect above already refreshes.
  const seenReloadKey = useRef(kanbanReloadKey);
  useEffect(() => {
    if (seenReloadKey.current === kanbanReloadKey) return;
    seenReloadKey.current = kanbanReloadKey;
    refreshNeedsYouRef.current();
  }, [kanbanReloadKey]);

  // Stream visual-QC progress: append every phase to the log except the
  // terminal "result" phase, whose raw verdict-JSON message is parsed into
  // qcVerdict for the card instead of rendered as a log line. A "result" or
  // "error" phase also clears the in-flight "Verifying…" state.
  //
  // Events from a superseded run (the user started QC on another story) are
  // dropped, so a late verdict never lands on the wrong story.
  useEffect(() => {
    const un = listen<QcEvent>("qc-progress", (e) => {
      const p = e.payload;
      if (p.story_path !== qcStoryRef.current) return;
      if (p.phase === "result") {
        try { setQcVerdict(JSON.parse(p.message) as QcVerdict); }
        catch { /* malformed verdict payload — leave qcVerdict unset */ }
        setVerifyingStoryPath((cur) => (cur === p.story_path ? null : cur));
      } else {
        setQcPhases((prev) => [...prev, p]);
        if (p.phase === "error") setVerifyingStoryPath((cur) => (cur === p.story_path ? null : cur));
      }
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // On load: save what a crash left unfinished, then replay `gid`'s previous
  // session's persisted timeline into the Main Terminal. Skipped while a
  // session is running (a reload then keeps its live log). A crash resume for
  // another project opens that project's tab without activating it, and only
  // its "↻" lines go in the log (not gid's previous session).
  async function replayPreviousSession(gid: number) {
    try {
      const st = await invoke<OrchestrationState>("get_orchestration_state");
      if (st.mode !== "stopped") return;
      const rec = await invoke<{ lines: string[]; crashed: { group_id: number; session: string; started_ms: number; resumed: boolean; selection?: string[] | null } | null; resume: boolean }>(
        "reconcile_after_restart", { groupId: gid });
      const reconciled = rec.lines;
      const crashed = rec.crashed && rec.resume ? rec.crashed : null;
      const switched = crashed !== null && crashed.group_id !== gid;
      const events = await invoke<TimelineEvent[]>("read_timeline", { groupId: gid, session: null });
      const ids = await invoke<string[]>("list_timeline_sessions", { groupId: gid });
      const lines: string[] = [];
      // Another project's resumed run: gid's previous session is not its log.
      if (events.length > 0 && !switched) {
        lines.push(`— previous session ${ids[0] ?? ""} —`);
        for (const e of events) { const l = renderTimelineLine(e); if (l) lines.push(l); }
        lines.push("— end —");
      }
      for (const r of reconciled) lines.push(`↻ ${r}`);
      if (crashed) lines.push("↻ resuming the interrupted run");
      // The log belongs to the project whose run it holds (see replayOwner).
      // Claimed before the lines go in and before the resume starts, so
      // neither is cleared.
      const owner = replayOwner(crashed?.group_id ?? null, gid, lines.length > 0);
      if (owner != null) claimAgents(owner);
      if (lines.length > 0) setBriefLog((prev) => [...lines, ...prev]);
      // A crash or power loss: restart the run, once per launch, never in a loop.
      if (crashed && !crashResumeRef.current) {
        crashResumeRef.current = true;
        // Its project's tab opens if hidden; the active tab stays.
        commitTabs(revealTab(tabsRef.current, crashed.group_id));
        // The line under the strip while this Start starts (see resumeLine): the
        // cut-off session's last event when the replay read that session, else
        // the run's start.
        const cutOffSession = !switched && ids[0] === crashed.session;
        setResuming(resumeAt(crashed.started_ms, cutOffSession ? events : []));
        try {
          // The resumed run keeps the interrupted run's Play selection.
          await invoke("start_orchestration", { groupId: crashed.group_id, resumed: true, selection: crashed.selection ?? null });
        } catch (err) {
          setBriefLog((prev) => [...prev, `❌  could not resume the interrupted run: ${String(err)}`]);
        } finally {
          setResuming(null);
        }
        setOrch(await invoke<OrchestrationState>("get_orchestration_state").catch(() => null));
      }
    } catch { /* nothing recorded */ }
  }

  // Launch: (a) the project list; (b) the saved frame, or the one-time
  // carry-over of the old keys; (c) the saved tab, activated; (d) the restart
  // check, once; (e) the state snapshot.
  useEffect(() => {
    if (launchedRef.current) return;
    launchedRef.current = true;
    void (async () => {
      const list = await refreshGroups();
      // The registry is unavailable: keep the defaults and store nothing.
      if (list === null) return;
      const ids = list.map((g) => g.id);
      // A failed read is told apart from a missing key (null): see planLaunch.
      const get = (key: string): Promise<KeyRead> =>
        invoke<string | null>("get_app_state", { key }).then(
          (value): KeyRead => ({ failed: false, value: value ?? null }),
          (): KeyRead => ({ failed: true }),
        );
      const plan = planLaunch(
        {
          openTabs: await get("open_tabs"),
          activeTab: await get("active_tab"),
          nav: await get("nav"),
          timelineTab: await get("timeline_tab"),
          boardComponent: await get("board_component"),
          sidebarCollapsed: await get("sidebar_collapsed"),
        },
        ids,
      );
      // The frame to show, and whether it is stored from now on (false after
      // a failed read: nothing is written for the rest of this app session).
      let frame: Frame;
      let saves = true;
      let carried = false;
      let collapsedNow = false;
      if (plan.kind === "failed") {
        frame = plan.frame;
        saves = false;
      } else if (plan.kind === "restored") {
        frame = plan.frame;
        collapsedNow = plan.collapsed;
      } else {
        collapsedNow = plan.collapsed;
        const old = carriedValues({
          viewMode: await get("view_mode"),
          activeGroupId: await get("active_group_id"),
          activeComponentPath: await get("active_component_path"),
        });
        if (old === null) {
          // An old key could not be read: carrying over now would lose it.
          frame = defaultFrame(ids);
          saves = false;
        } else {
          const oldId = oldActiveId(old.activeGroupId, ids);
          let comps: string[] = [];
          if (oldId != null) {
            try { comps = (await invoke<ProjectGroupDetail>("get_project_group", { id: oldId })).components.map((c) => c.path); }
            catch { /* the old component choice is dropped */ }
          }
          frame = frameFromCarry(carryOver(old, ids, comps));
          carried = true;
        }
      }
      setNav(frame.nav);
      setTimelineTabRaw(frame.timelineTab);
      setBoardComponent(frame.boardComponent);
      setCollapsed(collapsedNow);
      frameReadyRef.current = true;
      frameSavesRef.current = saves;
      if (carried) for (const [k, v] of frameKeys(frame)) saveKey(k, v);
      commitTabs(frame.tabs);
      const target = replayTarget(frame.tabs.active, frame.tabs.open, ids);
      if (target != null) await replayPreviousSession(target);
      // A running session (after a reload) owns the Agents content, and its
      // project's tab opens if hidden.
      try {
        const st = await invoke<OrchestrationState>("get_orchestration_state");
        setOrch(st);
        if (sessionActive(st.mode) && st.group_id != null) {
          if (ids.includes(st.group_id)) commitTabs(revealTab(tabsRef.current, st.group_id));
          claimAgents(st.group_id);
        }
      }
      catch { /* no orchestration running */ }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Cells with their per-run terminal state merged in (see `runState`). Used for
  // all display + derived state so a raced-ahead done/error is reflected.
  const displayAgents = agents.map((a) =>
    a.runId && runState[a.runId] ? { ...a, ...runState[a.runId] } : a
  );

  // The project the one session belongs to (or is being started for), and
  // whether that is the active project. Everything that describes the run is
  // shown only where runHere.
  const runGroupId = runGroup(orch, playingGroup);
  const runHere = ownsHere(runGroupId, activeGroupId);
  // Any session app-wide, whichever project it belongs to.
  const anySession = startingNow || sessionActive(orch?.mode);
  // The Agents content (and the running marks derived from its cells) is the
  // owner's: shown only on the owner's project.
  const agentsHere = ownsHere(agentsOwner, activeGroupId);
  const liveOwner = liveOwnerOf(agentsOwner, initing, displayAgents);
  const groupNames = useMemo(() => Object.fromEntries(groups.map((g) => [g.id, g.name])) as Record<number, string>, [groups]);
  // Why nothing may start on the active project: another project's session,
  // or another project's live brief generation / story run. Null when starting is allowed.
  const blockedStart = startBlock({ here: activeGroupId, runGroup: runGroupId, liveOwner, names: groupNames });
  // Every project's needs count (the Needs-you group of its Notifications).
  // A refused start is not a need: it adds only to its own tab's dot.
  const needsByProject = useMemo(() => needsCounts(notices), [notices]);
  const dotNeeds = dotCounts(needsByProject, activeGroupId, startErrors.length > 0);

  const runningStoryPaths = agentsHere
    ? displayAgents.filter((a) => a.status === "running" && a.storyPath).map((a) => a.storyPath as string)
    : [];

  // The run as every project sees it (its own project, the app-wide mode).
  const runView: RunView = {
    group: runGroupId,
    mode: startingNow ? "preparing" : (orch?.mode ?? null),
    running: orch?.running ?? 0,
    queued: orch?.queued ?? 0,
  };
  // The session's mode on this project, or null when the run is elsewhere.
  const modeHere = hereMode(runHere, startingNow, orch?.mode);
  const waitingText = (orch?.mode === "running" || orch?.mode === "halting") ? pacingText(orch?.pacing, nowMs) : "";
  const stripPartsHere = stripParts({
    runHere,
    mode: modeHere,
    running: orch?.running ?? 0,
    queued: orch?.queued ?? 0,
    step: startStep,
    nowMs,
    ended: sessionEnded,
    needs: activeGroupId != null ? needsByProject[activeGroupId] ?? 0 : 0,
    counts: boardCounts,
    waiting: waitingText,
    // briefStatus speaks for the last start (the brief's stage, "Also running …",
    // a failed story run), so it shows only on the Agents content's project.
    notice: agentsHere ? (briefRun ? stripText(briefRun, nowMs) : briefStatus) : "",
    noticeBusy: agentsHere && briefRun != null,
  });
  const resumeHere = resumeLine(resuming, modeHere);
  const stripRun = modeHere === "preparing" ? "starting" : modeHere === "running" ? "running" : modeHere === "halting" ? "stopping" : "idle";
  const stripDetail = runHere && sessionActive(modeHere)
    ? detailLines({ usd: orch?.usd_spent ?? 0, roles: rolesLine, pacing: orch?.pacing ?? [], runStartedMs, nowMs })
    : null;
  const projects = useMemo(() => groups.map((g) => ({ id: g.id, name: g.name })), [groups]);
  const chips = allChips(projects, runView, needsByProject);
  const dots: Record<number, { tone: Dot; title: string }> = {};
  for (const g of groups) {
    const tone = tabDot(g.id, runView, dotNeeds);
    dots[g.id] = { tone, title: dotTitle(tone, dotNeeds[g.id] ?? 0) };
  }

  // Settings → the project's part: Generate brief and Remove follow today's one-at-a-time rules.
  const briefBlocked = blockedStart ?? (initing ? "Wait for the brief to finish" : null);
  const removeBlocked = anySession ? "Stop the run first" : initing ? "Wait for the brief to finish" : null;

  // Notifications, for the active tab: its rows, the badge (also on the
  // sidebar's Chat item), the chosen entry (the first need when nothing is
  // chosen or the chosen key no longer resolves). The asked-for key is kept,
  // so a need asked for before it loaded is shown once it does.
  const tabKey = String(tabs.active);
  const noticeRows = useMemo(() => rowsFor(tabs.active, notices, groupNames), [tabs.active, notices, groupNames]);
  const chatBadge = badgeFor(tabs.active, notices);
  const askedKey = chosenNotice[tabKey] ?? null;
  const chosen = detailRow(noticeRows, askedKey);
  const chosenKey = chosen ? rowKey(chosen) : null;

  // Chat → Notifications on this tab, with `needKey` chosen, else the first need.
  function openNotifications(needKey?: string) {
    changeNav("chat");
    setChatSide("notifications");
    setChosenNotice((m) => ({ ...m, [tabKey]: needKey ?? firstChoice(noticeRows) }));
  }

  function onChatSide(side: "chats" | "notifications") {
    setChatSide(side);
    if (side === "notifications" && chosenNotice[tabKey] == null) {
      setChosenNotice((m) => ({ ...m, [tabKey]: firstChoice(noticeRows) }));
    }
  }

  // Choosing an entry shows it and marks it read (unread news only).
  function chooseNotice(key: string) {
    setChosenNotice((m) => ({ ...m, [tabKey]: key }));
    const row = chosenRow(noticeRows, key);
    if (row && row.notice.unread && row.notice.stored_ids.length > 0) {
      void invoke("mark_notifications_read", { groupId: row.projectId, ids: row.notice.stored_ids })
        .then(() => refreshNotices(), () => {});
    }
  }

  function markAllNoticesRead() {
    const calls: Promise<unknown>[] = Object.entries(unreadIds(noticeRows.earlier))
      .map(([pid, ids]) => invoke("mark_notifications_read", { groupId: Number(pid), ids }));
    for (const [pid, d] of Object.entries(dismissable(noticeRows.needs))) {
      calls.push(invoke("dismiss_needs", { groupId: Number(pid), keys: d.keys, storedIds: d.stored }));
    }
    if (calls.length > 0) void Promise.allSettled(calls).then(() => refreshNotices());
  }

  // Dismiss one Needs-you row (a stopped run, a failed PR). The detail falls back
  // to the first need when this row is gone, as `detailRow` does for any missing key.
  function dismissNotice(row: NoticeRow) {
    if (row.notice.dismiss_key === null) return;
    void invoke("dismiss_needs", { groupId: row.projectId, keys: [row.notice.dismiss_key], storedIds: row.notice.stored_ids })
      .then(() => refreshNotices(), () => {});
  }

  // An answer's result line goes under the notice it names (it keeps its
  // earlier lines: a waiting answer reports again later).
  function addAnswerLine(groupId: number, noticeId: string, line: string) {
    const k = answerKey(groupId, noticeId);
    setAnswerLines((m) => ({ ...m, [k]: [...(m[k] ?? []), line] }));
  }

  // The `answer-result` event carries every result (an answer's and a Start
  // again's, from here or from Telegram): the line, then the notices and the
  // Board follow, as the Board's own hand move does.
  useEffect(() => {
    const un = listen<{ group_id: number; notice_id: string; line: string }>("answer-result", (e) => {
      addAnswerLine(e.payload.group_id, e.payload.notice_id, e.payload.line);
      setKanbanReloadKey((k) => k + 1);
      refreshNeedsYouRef.current();
    });
    return () => { void un.then((f) => f()); };
  }, []);

  // A button of "Your answer". Its result comes back as the event (shown once);
  // a refused call is shown as a line here.
  async function answerNotice(row: NoticeRow, kind: AnswerKind, note: string | null) {
    const noticeId = row.notice.stored_ids[0];
    if (!noticeId) return;
    setAnswerBusy(true);
    try {
      await invoke("answer_notice", { groupId: row.projectId, noticeId, kind, note });
    } catch (e) {
      addAnswerLine(row.projectId, noticeId, String(e));
    } finally {
      setAnswerBusy(false);
    }
  }

  async function startAgain(row: NoticeRow) {
    const noticeId = row.notice.stored_ids[0];
    if (!noticeId) return;
    setAnswerBusy(true);
    try {
      await invoke("start_again", { groupId: row.projectId, noticeId });
    } catch (e) {
      addAnswerLine(row.projectId, noticeId, String(e));
    } finally {
      setAnswerBusy(false);
    }
  }

  // "Answer S-1 first.": that ticket's need, in the same project.
  function goToNeed(row: NoticeRow, storyId: string) {
    const key = needKeyFor(noticeRows, row.projectId, storyId);
    if (key) setChosenNotice((m) => ({ ...m, [String(tabs.active)]: key }));
  }

  // A notification's button. On All it first switches to the entry's own
  // project tab; everything after uses the entry's project id, never the tab
  // this handler was made on.
  function onNoticeAction(row: NoticeRow, id: ButtonId) {
    const pid = row.projectId;
    const n = row.notice;
    if (tabsRef.current.active !== pid) {
      goTab(pid);
      setChosenNotice((m) => ({ ...m, [String(pid)]: rowKey(row) }));
    }
    switch (id) {
      case "ticket":
        if (!n.story_file) return;
        if (n.component_path) pickComponentFor(pid, n.component_path);
        setStoryToOpen({ story_file: n.story_file, story_id: n.story ?? "" });
        changeNav("board");
        return;
      case "report":
      case "summary":
        if (n.report) setNoticeReport({ groupId: pid, path: n.report });
        return;
      case "timeline":
        setTimelineViews((m) => ({ ...m, [pid]: { run: n.session, show: "all", ticket: null } }));
        changeTimelineTab("events");
        changeNav("timeline");
        return;
      case "settings":
        setSettingsPart("mezkaa");
        changeNav("settings");
        return;
      case "pr":
        if (n.url) void openUrl(n.url).catch(() => {});
        return;
      case "pulls":
        if (n.kind === "pr_comments" && n.feature) setPullsFocus(n.feature);
        changeNav("pulls");
        return;
      case "roadmap":
        changeNav("roadmap");
        return;
      case "again":
        void startAgain(row);
        return;
    }
  }

  const showAgents = agentsShown(screen, timelineTab);

  // Keyboard shortcuts: one listener; the handler is refreshed each render so
  // it reads the current state.
  const onKeyRef = useRef<(e: KeyboardEvent) => void>(() => {});
  onKeyRef.current = (e: KeyboardEvent) => {
    // The four dialogs App owns, plus any other dialog on screen (report
    // viewers, Settings' confirm).
    const modalOpen = modal !== null || runStory !== null || document.querySelector(".modal-backdrop") !== null;
    const action = matchShortcut(
      { key: e.key, meta: e.metaKey, ctrl: e.ctrlKey, shift: e.shiftKey, alt: e.altKey },
      { modalOpen, typing: isTypingTarget(document.activeElement as HTMLElement | null) },
    );
    if (!action) return;
    const cur = tabsRef.current;
    if (action.type === "nav") {
      if (navDisabledReason(action.nav, cur.active) !== null) return;
      changeNav(action.nav);
    } else if (action.type === "tab") {
      const t = tabAtShortcut(cur, action.n);
      if (t === null) return;
      goTab(t);
    } else if (action.type === "cycle") {
      goTab(cycle(cur, action.dir));
    } else if (action.type === "notifications") {
      openNotifications();
    } else {
      changeNav("settings");
    }
    e.preventDefault();
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => onKeyRef.current(e);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  function screenContent() {
    switch (screen) {
      case "chat":
        return (
          <ChatScreen
            {...chat.screen}
            side={chatSide}
            onSide={onChatSide}
            badge={chatBadge}
            notifications={{
              list: { rows: noticeRows, chosen: chosenKey, onChoose: chooseNotice, onMarkAllRead: markAllNoticesRead },
              detail: {
                row: chosen,
                lines: chosen ? linesFor(answerLines, chosen) : [],
                busy: answerBusy,
                onAction: onNoticeAction,
                onDismiss: dismissNotice,
                onAnswer: (row, kind, note) => void answerNotice(row, kind, note),
                onGoTo: goToNeed,
                canGoTo: (row, id) => needKeyFor(noticeRows, row.projectId, id) !== null,
              },
            }}
          />
        );
      case "board":
        return (
          <KanbanView
            activeGroupDetail={groupDetail}
            activeComponentPath={activeComponentPath}
            onNewStory={() => setModal("newStory")}
            onPickComponent={pickComponent}
            newStoryBlocked={activeComponentPath ? null : "Pick a component first"}
            reloadKey={kanbanReloadKey}
            storyToOpen={storyToOpen}
            onStoryOpened={() => setStoryToOpen(null)}
            // No manual Run (or hand move) while any session is active or
            // another project's run blocks starting here.
            autopilotActive={anySession || blockedStart != null}
            onRunStory={async (s) => {
              try { setAvailableEngines(await invoke<string[]>("available_engines")); }
              catch { setAvailableEngines([]); }
              setRunStory({ path: s.file, id: s.id });
            }}
            runningStoryPaths={runningStoryPaths}
            onVerifyStory={verifyStory}
            verifyingStoryPath={verifyingStoryPath}
            qcStoryPath={qcStoryPath}
            qcPhases={qcPhases}
            qcVerdict={qcVerdict}
            phrases={runHere ? cardPhrases : NO_PHRASES}
          />
        );
      case "timeline":
        // Agents is the always-mounted terminal host above.
        return timelineTab === "events" && activeGroupId != null ? (
          <TimelineEvents
            groupId={activeGroupId}
            runHere={runHere}
            view={timelineViews[activeGroupId] ?? DEFAULT_TIMELINE_VIEW}
            onView={(v) => setTimelineViews((m) => ({ ...m, [activeGroupId]: v }))}
            onOpenTicket={(id) => { setStoryToOpen({ story_file: "", story_id: id }); changeNav("board"); }}
          />
        ) : null;
      case "pulls":
        return activeGroupId != null ? (
          <PullsScreen
            groupId={activeGroupId}
            reloadKey={pullsReload}
            focusFeature={pullsFocus}
            onFocused={() => setPullsFocus(null)}
            onOpenTicket={(id) => { setStoryToOpen({ story_file: "", story_id: id }); changeNav("board"); }}
            onOpenNotification={(needId) => openNotifications(`${activeGroupId}:${needId}`)}
          />
        ) : null;
      case "roadmap":
        return activeGroupId != null ? (
          <RoadmapScreen
            key={activeGroupId}
            groupId={activeGroupId}
            name={groupNames[activeGroupId] ?? groupDetail?.summary.name ?? ""}
            view={roadmaps[activeGroupId] ?? null}
            loadError={roadmapErrors[activeGroupId] ?? null}
            reload={() => loadRoadmap(activeGroupId)}
            onOpenTicket={(id) => { setStoryToOpen({ story_file: "", story_id: id }); changeNav("board"); }}
            engines={availableEngines}
            onEngines={setAvailableEngines}
          />
        ) : null;
      case "settings":
        return (
          <SettingsScreen
            part={effectiveSettingsPart(settingsPart, tabs.active)}
            projectAvailable={tabs.active !== "all"}
            onPart={setSettingsPart}
            update={{ ...update, blocked: updateBlocked, onInstall: installUpdate }}
            project={groupDetail}
            projectName={activeGroupId != null ? groupNames[activeGroupId] ?? groupDetail?.summary.name ?? null : null}
            configTarget={configTarget}
            onOpenConfig={(path) => void openComponentConfig(path)}
            onCloseConfig={() => setConfigTarget(null)}
            onConfigSaved={() => { if (activeGroupId != null) void selectGroup(activeGroupId); }}
            onGenerateBrief={(path) => void runInit(path)}
            briefBlocked={briefBlocked}
            briefRun={briefRun}
            onRemoveProject={() => {
              if (activeGroupId == null) return;
              void removeGroup(activeGroupId, groupNames[activeGroupId] ?? groupDetail?.summary.name ?? "this project");
            }}
            removeBlocked={removeBlocked}
          />
        );
      default:
        return null;
    }
  }

  return (
    <div className="app">
      <Sidebar
        collapsed={collapsed}
        onToggleCollapsed={toggleCollapsed}
        onNewProject={() => setModal("wizard")}
        nav={nav}
        tab={tabs.active}
        onNav={changeNav}
        meters={meters}
        version="V 0.1"
        chatBadge={chatBadge}
        roadmapMark={navMark(activeGroupId != null ? roadmaps[activeGroupId] : undefined)}
      />

      <main className="content">
        <ProjectTabs
          projects={projects}
          open={tabs.open}
          active={tabs.active}
          dots={dots}
          onActivate={goTab}
          onHide={(id) => commitTabs(hideTab(tabsRef.current, id))}
          onOpen={goTab}
          onMove={(id, to) => commitTabs(moveTab(tabsRef.current, id, to))}
        />
        <StatusStrip
          tab={tabs.active}
          parts={stripPartsHere}
          chips={chips}
          onChip={goTab}
          onNeeds={() => openNotifications()}
          run={stripRun}
          blocked={blockedStart}
          onRun={() => { if (activeGroupId != null) void play(activeGroupId, null); }}
          onGuided={() => { if (activeGroupId != null) openGuidedPlay(activeGroupId); }}
          onStop={() => void stopAutopilot()}
          detail={stripDetail}
          activity={runHere && sessionActive(modeHere) ? orch?.activity : null}
          onUpdate={update.ready ? () => { setSettingsPart("mezkaa"); changeNav("settings"); } : null}
        />
        <BusyLine jobs={busy?.jobs ?? []} />
        {resumeHere && <div className="strip-resume" role="status">{resumeHere}</div>}
        {/* Keyed by the reasons: a new refusal starts with "(n more)" folded. */}
        {activeGroupId != null && startErrors.length > 0 && (
          <StartRefused key={startErrors.join("\n")} errors={startErrors} onDismiss={() => setStartErrors([])} />
        )}
        {screen === "timeline" && (
          <div className="run-tabs" role="tablist">
            {([["events", "Events"], ["agents", "Agents"]] as const).map(([t, label]) => (
              <button
                key={t}
                role="tab"
                aria-selected={timelineTab === t}
                className={timelineTab === t ? "active" : ""}
                onClick={() => changeTimelineTab(t)}
              >{label}</button>
            ))}
          </div>
        )}
        <div className="content-view">
          {/* Terminal (Timeline → Agents) stays MOUNTED on every screen and
              tab — hidden with CSS, never unmounted — so its imperative xterm
              terminal (and the live run's output it holds) survives any trip
              away and back. It sits OUTSIDE the key={screen} boundary below,
              which force-remounts its subtree on every screen change. */}
          <ErrorBoundary>
            <div
              className="terminal-host"
              style={{ display: showAgents ? undefined : "none", width: "100%", height: "100%", position: "relative" }}
            >
              {/* Another project's (or nobody's) content: hidden, not unmounted,
                  so a live run keeps its output; the note covers it. The
                  wrapper is unpositioned, so an expanded cell still anchors
                  to the host. */}
              {!agentsHere && (
                <div className="muted" style={{ position: "absolute", inset: 0, margin: 0, padding: "14px 10px" }}>
                  Nothing has run here since Mezkaa opened. Events has this project's history.
                </div>
              )}
              <div style={{ height: "100%", visibility: agentsHere ? undefined : "hidden" }}>
              <TerminalView
                agents={displayAgents}
                agentLogs={agentLogs}
                onCloseAgent={(id) => {
                  const a = displayAgents.find((x) => x.id === id);
                  // A checking run's engine has already exited; nothing to cancel.
                  if (a?.status === "running" && !a.checking && a.runId) void invoke("cancel_agent_run", { runId: a.runId });
                  const rid = a?.runId;
                  setAgents((list) => list.filter((x) => x.id !== id));
                  // Reclaim the closed run's per-run buffers.
                  if (rid) {
                    closedRunsRef.current.add(rid);
                    setAgentLogs((m) => { const n = { ...m }; delete n[rid]; return n; });
                    setRunState((m) => { const n = { ...m }; delete n[rid]; return n; });
                  }
                }}
                briefLog={briefLog}
              />
              </div>
            </div>
          </ErrorBoundary>
          {!showAgents && (
            <ErrorBoundary key={screen}>
              {screenContent()}
            </ErrorBoundary>
          )}
        </div>
      </main>

      {modal === "wizard" && (
        <ProjectWizard
          onClose={() => setModal(null)}
          onCreated={(summary) => {
            setModal(null);
            // The new project opens as the last tab and becomes active.
            void refreshGroups().then(() => goTab(summary.id));
          }}
        />
      )}
      {modal === "newStory" && activeComponentPath && activeGroupId != null && (
        <NewStoryModal
          groupId={activeGroupId}
          componentPath={activeComponentPath}
          onClose={() => setModal(null)}
          onCreated={() => { setModal(null); setKanbanReloadKey((k) => k + 1); }}
        />
      )}
      {modal === "guidedPlay" && activeGroupId != null && groupDetail && (
        <GuidedPlayModal
          projectName={groupDetail.summary.name}
          componentPaths={componentPaths}
          onClose={() => setModal(null)}
          onPlay={(ids) => play(activeGroupId, ids)}
          errors={startErrors}
          progress={playing ? startingText(startStep, nowMs) : null}
        />
      )}

      {noticeReport && (
        <ReportModal groupId={noticeReport.groupId} path={noticeReport.path} onClose={() => setNoticeReport(null)} />
      )}

      {runStory && (
        <EnginePicker
          engines={availableEngines ?? []}
          onClose={() => setRunStory(null)}
          onPick={async (engine) => {
            const story = runStory;
            setRunStory(null);
            // The story's own component, so a run from "All components" works.
            const componentPath = componentRootOfStoryFile(story.path) ?? activeComponentPath;
            if (!componentPath || activeGroupId == null || blockedStart != null) return;
            // Before start_agent_run: the run streams from a background thread
            // and may beat the invoke's return.
            claimAgents(activeGroupId);
            try {
              const runId = await invoke<string>("start_agent_run", {
                componentPath,
                storyPath: story.path,
                engine,
              });
              manualRunsRef.current.add(runId);
              setAgents((prev) =>
                prev.some((a) => a.runId === runId)
                  ? prev
                  : [
                      ...prev,
                      {
                        id: prev.reduce((mx, a) => Math.max(mx, a.id), 0) + 1,
                        engine,
                        title: story.id,
                        status: "running",
                        runId,
                        storyId: story.id,
                        storyPath: story.path,
                      },
                    ]
              );
              changeNav("timeline");
              changeTimelineTab("agents");
            } catch (err) {
              setBriefStatus(`run failed: ${String(err)}`);
            }
          }}
        />
      )}
    </div>
  );
}

export default App;
