import { NAV_ITEMS, effectiveNav, navDisabledReason, type Nav } from "./nav";
import type { TabId } from "./tabs";
import type { MeterRow } from "./meters";
import "./frame.css";

interface Props {
  collapsed: boolean;
  onToggleCollapsed: () => void;
  onNewProject: () => void;
  /** The stored screen; the highlight uses effectiveNav(nav, tab). */
  nav: Nav;
  tab: TabId;
  /** Also called with "settings". */
  onNav: (nav: Nav) => void;
  meters: MeterRow[];
  version: string;
  /** Chat's Notifications badge (needs in red, else unread news in grey); a dot when collapsed. */
  chatBadge: { count: number; tone: "red" | "grey" } | null;
  /** The active project's generation on the Roadmap item: running, or waiting at the first stop. */
  roadmapMark: "running" | "waits" | null;
}

const ROADMAP_MARKS = {
  running: { tone: "green", title: "Generating" },
  waits: { tone: "red", title: "Waits for you" },
} as const;

export default function Sidebar(p: Props) {
  const current = effectiveNav(p.nav, p.tab);
  const c = p.collapsed;
  const metersShown = c ? p.meters.filter((m) => m.percent !== null) : p.meters;
  return (
    <nav
      className={c ? "sidebar-frame collapsed" : "sidebar-frame"}
      style={{ ["--sidebar-w" as string]: c ? "56px" : "220px" }}
    >
      <div className="sidebar-head">
        {!c && <span className="sidebar-brand">Mezkaa</span>}
        <button
          className="sidebar-toggle"
          title={c ? "Expand sidebar" : "Collapse sidebar"}
          onClick={p.onToggleCollapsed}
        >{c ? "⇥" : "⇤"}</button>
      </div>
      <button
        className="sidebar-new"
        title="New Project"
        onClick={p.onNewProject}
      >{c ? "＋" : "＋ New Project"}</button>
      {!c && <div className="sidebar-label">Navigate</div>}
      {NAV_ITEMS.map((it) => {
        const reason = navDisabledReason(it.nav, p.tab);
        const cls = ["sidebar-item"];
        if (current === it.nav) cls.push("on");
        const badge = it.nav === "chat" ? p.chatBadge : null;
        const mark = it.nav === "roadmap" && p.roadmapMark !== null ? ROADMAP_MARKS[p.roadmapMark] : null;
        return (
          <button
            key={it.nav}
            className={cls.join(" ")}
            title={reason ?? it.label}
            disabled={reason !== null}
            onClick={() => p.onNav(it.nav)}
          >
            <span className="sidebar-icon">
              {it.icon}
              {badge && c && <i className={`sidebar-badge-dot ${badge.tone}`} aria-label={`${badge.count} notifications`} />}
              {mark && c && <i className={`sidebar-badge-dot ${mark.tone}`} role="img" title={mark.title} aria-label={mark.title} />}
            </span>
            {!c && <span className="sidebar-text">{it.label}</span>}
            {badge && !c && <span className={`sidebar-badge ${badge.tone}`}>{badge.count}</span>}
            {mark && !c && <span className={`tabs-dot ${mark.tone}`} role="img" title={mark.title} aria-label={mark.title} />}
            {!c && <kbd>{it.key}</kbd>}
          </button>
        );
      })}
      <div className="sidebar-spacer" />
      {metersShown.length > 0 && (
        <div className="sidebar-meters">
          {metersShown.map((m) =>
            c ? (
              <div key={m.engine} className={`sidebar-meter compact ${m.tone}`} title={m.title}>
                {m.label.slice(0, 1)} {m.percent}%
              </div>
            ) : (
              <div key={m.engine} className={`sidebar-meter ${m.tone}`} title={m.title}>
                <div className="sidebar-meter-line">
                  <span>{m.label}</span>
                  <span>{m.percent === null ? "—" : `${m.percent}%`}</span>
                </div>
                {m.percent !== null && (
                  <div className="sidebar-bar"><i style={{ width: `${Math.max(0, Math.min(100, m.percent))}%` }} /></div>
                )}
              </div>
            ),
          )}
        </div>
      )}
      <button
        className={current === "settings" ? "sidebar-item on" : "sidebar-item"}
        title="Settings"
        onClick={() => p.onNav("settings")}
      >
        <span className="sidebar-icon">⚙</span>
        {!c && <span className="sidebar-text">Settings</span>}
        {!c && <span className="sidebar-version">{p.version}</span>}
      </button>
    </nav>
  );
}
