import { Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import ReportModal from "../shell/ReportModal";
import {
  ALL_RUNS, ALL_RUNS_LIMIT, dayOf, filterRows, liveRunId, rowsOf, runLabel, runsForAll,
  reloadsOnProgress, ticketPrefix, ticketsIn, trustedLinks, type Row, type ShowFilter, type TimelineView,
} from "./events";
import type { JudgeEvent, RunInfo, TimelineEvent } from "../types";
import "./timeline.css";

interface Props {
  groupId: number;
  runHere: boolean;
  view: TimelineView;
  onView: (v: TimelineView) => void;
  onOpenTicket: (id: string) => void;
}

interface Section { run: RunInfo; rows: Row[] }

const SHOWS: [ShowFilter, string][] = [["all", "All"], ["decisions", "Decisions"], ["problems", "Problems"], ["prs", "PRs"]];
const RELOAD_MS = 300;
const NEAR_BOTTOM_PX = 40;

function hhmm(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

// The Timeline's Events tab: every event of one run, or of the newest runs
// in turn, with Show and Ticket filters. A live run reloads as it goes.
export default function TimelineEvents({ groupId, runHere, view, onView, onOpenTicket }: Props) {
  const [runs, setRuns] = useState<RunInfo[] | null>(null);
  const [sections, setSections] = useState<Section[]>([]);
  const [trusted, setTrusted] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<string | null>(null);

  // Only the newest load may land: an older one answering late is dropped.
  const seq = useRef(0);
  const scroller = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);       // false once the user scrolled up from the bottom
  const lastViewKey = useRef("");
  const live = runs ? liveRunId(runs, runHere) : null;

  const load = useCallback(() => {
    const mine = ++seq.current;
    (async () => {
      const list = await invoke<RunInfo[]>("list_runs", { groupId });
      const shown = view.run === ALL_RUNS ? runsForAll(list)
        : view.run === null ? list.slice(0, 1)
        : list.filter((r) => r.id === view.run);
      const secs: Section[] = [];
      for (const run of shown) {
        const events = await invoke<TimelineEvent[]>("read_timeline", { groupId, session: run.id });
        if (mine !== seq.current) return;
        secs.push({ run, rows: rowsOf(events, run.id) });
      }
      const cards = await invoke<{ rows: { url: string | null }[] }[]>("list_pulls", { groupId }).catch(() => []);
      if (mine !== seq.current) return;
      setError(null);
      setRuns(list);
      setSections(secs);
      setTrusted(trustedLinks(cards));
    })().catch((e) => { if (mine === seq.current) setError(String(e)); });
  }, [groupId, view.run]);

  useEffect(() => { load(); }, [load]);

  // Live reload, at most once per RELOAD_MS. The refs keep the listener
  // current without re-subscribing.
  const runHereRef = useRef(runHere);
  runHereRef.current = runHere;
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    const un = listen<JudgeEvent>("judge-progress", () => {
      if (!reloadsOnProgress(runHereRef.current)) return;
      if (timer !== null) return;
      timer = setTimeout(() => { timer = null; load(); }, RELOAD_MS);
    });
    return () => {
      if (timer !== null) clearTimeout(timer);
      void un.then((f) => f());
    };
  }, [load]);

  // A run started with this screen open: reload once when this project
  // takes the run (the initial load above covers the first mount).
  const prevRunHere = useRef(runHere);
  useEffect(() => {
    if (runHere && !prevRunHere.current) load();
    prevRunHere.current = runHere;
  }, [runHere, load]);

  const allRows = sections.flatMap((s) => s.rows);
  const tickets = ticketsIn(allRows);
  const shownLive = live !== null && sections.some((s) => s.run.id === live);

  // A finished run opens at its top; a live one follows its newest line
  // unless the user scrolled up.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const key = `${groupId}|${view.run}|${view.run === null ? sections[0]?.run.id ?? "" : ""}`;
    if (key !== lastViewKey.current) {
      lastViewKey.current = key;
      pinned.current = true;
      el.scrollTop = shownLive ? el.scrollHeight : 0;
      return;
    }
    if (shownLive && pinned.current) el.scrollTop = el.scrollHeight;
  }, [sections, shownLive, groupId, view.run]);

  function onScroll() {
    const el = scroller.current;
    if (el) pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < NEAR_BOTTOM_PX;
  }

  const set = (p: Partial<TimelineView>) => onView({ ...view, ...p });
  const clear = () => onView({ run: view.run, show: "all", ticket: null });

  function renderRows(rows: Row[]) {
    let day = "";
    return rows.map((r) => {
      const d = r.ts_ms !== null ? dayOf(r.ts_ms) : null;
      const heading = d !== null && d !== day ? d : null;
      if (d !== null) day = d;
      const prefix = ticketPrefix(r);
      return (
        <Fragment key={r.key}>
          {heading && <div className="tl-day">{heading}</div>}
          <div className="decision-line">
            <span className="decision-time">{r.ts_ms !== null ? hhmm(r.ts_ms) : ""}</span>
            <span className="decision-text" title={r.title}>
              {prefix ? (
                <>
                  <button className="tl-link" title={`Show only ${prefix}`} onClick={() => set({ ticket: prefix })}>{prefix}</button>
                  {r.text.slice(prefix.length)}
                </>
              ) : r.text}
              {r.report && <> <button className="tl-link" onClick={() => setReport(r.report)}>Open report</button></>}
              {r.url && trusted.has(r.url.toLowerCase()) && (
                <> <button className="tl-link" onClick={() => { void openUrl(r.url!).catch(() => {}); }}>Open PR</button></>
              )}
            </span>
          </div>
        </Fragment>
      );
    });
  }

  const noRuns = runs !== null && runs.length === 0;
  const filtered = sections.map((s) => ({ ...s, rows: filterRows(s.rows, view.show, view.ticket) }));
  const nothingLeft = !noRuns && runs !== null && filtered.every((s) => s.rows.length === 0)
    && (view.show !== "all" || view.ticket !== null);
  const picked = view.run ?? (runs && runs[0] ? runs[0].id : "");

  return (
    <div className="timeline-events">
      <div className="tl-bar">
        <label>Run{" "}
          <select
            value={view.run === ALL_RUNS ? ALL_RUNS : picked}
            disabled={noRuns || runs === null}
            onChange={(e) => set({ run: e.target.value === runs?.[0]?.id ? null : e.target.value, ticket: null })}
          >
            {(runs ?? []).map((r) => <option key={r.id} value={r.id}>{runLabel(r, r.id === live)}</option>)}
            <option value={ALL_RUNS}>All runs</option>
          </select>
        </label>
        <span className="tl-show" role="group" aria-label="Show">
          {SHOWS.map(([s, label]) => (
            <button key={s} className={view.show === s ? "active" : ""} onClick={() => set({ show: s })}>{label}</button>
          ))}
        </span>
        <label>Ticket{" "}
          <select value={view.ticket ?? ""} onChange={(e) => set({ ticket: e.target.value || null })}>
            <option value="">any</option>
            {view.ticket && !tickets.includes(view.ticket) && <option value={view.ticket}>{view.ticket}</option>}
            {tickets.map((t) => <option key={t} value={t}>{t}</option>)}
          </select>
          {view.ticket && <> <button className="tl-link" onClick={() => onOpenTicket(view.ticket!)}>Open {view.ticket} on the Board</button></>}
        </label>
      </div>
      {error && <div className="alert">{error}</div>}
      <div className="tl-list decisions" ref={scroller} onScroll={onScroll}>
        {runs === null ? <span className="muted">Loading…</span>
          : noRuns ? <span className="muted">No runs yet. Press ▶ Run to start one.</span>
          : nothingLeft ? (
            <span className="muted">Nothing matches these filters. <button className="tl-link" onClick={clear}>Clear filters</button></span>
          ) : view.run === ALL_RUNS ? (
            <>
              {runs.length > ALL_RUNS_LIMIT && (
                <div className="muted tl-note">Showing the newest {ALL_RUNS_LIMIT} of {runs.length} runs.</div>
              )}
              {filtered.map((s) => (
                <div key={s.run.id}>
                  <div className="tl-run">{runLabel(s.run, s.run.id === live)}</div>
                  {renderRows(s.rows)}
                </div>
              ))}
            </>
          ) : renderRows(filtered[0]?.rows ?? [])}
      </div>
      {report !== null && <ReportModal groupId={groupId} path={report} onClose={() => setReport(null)} />}
    </div>
  );
}
