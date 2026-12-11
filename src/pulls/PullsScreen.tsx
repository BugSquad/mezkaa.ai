import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import ReportModal from "../shell/ReportModal";
import { allFailed, failedLine, failedStates, openedText, rowBits, stateLabel, stateOf, ticketMark } from "./pulls";
import FeedbackBlock from "./FeedbackBlock";
import { createSequencer } from "./feedback";
import type { FeedbackCard, PullCard, PullState } from "../types";
import "./pulls.css";

interface Props {
  groupId: number;
  reloadKey: number;
  onOpenTicket: (id: string) => void;
  onOpenNotification: (needId: string) => void;
  /** A notice's jump: the card of this feature is scrolled into view once. */
  focusFeature?: string | null;
  onFocused?: () => void;
}

export default function PullsScreen({ groupId, reloadKey, onOpenTicket, onOpenNotification, focusFeature = null, onFocused }: Props) {
  const [cards, setCards] = useState<PullCard[] | null>(null);
  const [states, setStates] = useState<PullState[]>([]);
  // Why `pull_states` failed as a whole, or why `list_pulls` failed.
  const [statesError, setStatesError] = useState<string | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<FeedbackCard[]>([]);
  const [feedbackError, setFeedbackError] = useState<string | null>(null);
  // Every feedback request is numbered; an older answer never overwrites a newer one.
  const seq = useRef(createSequencer());
  const [report, setReport] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  // The project the screen shows now; answers for another project are dropped.
  const groupRef = useRef(groupId);
  groupRef.current = groupId;

  useEffect(() => {
    setCards(null);
    setFeedback([]);
    setFeedbackError(null);
    setReport(null);
    setListError(null);
  }, [groupId]);

  useEffect(() => {
    let cancelled = false;
    invoke<PullCard[]>("list_pulls", { groupId })
      .then((c) => {
        if (cancelled || groupRef.current !== groupId) return;
        setCards(c);
        setListError(null);
      })
      // Keep the cards already on screen; say what failed.
      .catch((e) => { if (!cancelled && groupRef.current === groupId) setListError(String(e)); });
    return () => { cancelled = true; };
  }, [groupId, reloadKey]);

  // The feedback the store holds (no GitHub call); the core's `feedback-changed` bumps reloadKey.
  function loadList() {
    const g = groupId;
    const token = seq.current.next();
    invoke<FeedbackCard[]>("list_feedback", { groupId: g })
      .then((f) => {
        if (groupRef.current !== g) return;
        setFeedbackError(null);
        if (seq.current.offer(token, "list") === "apply") setFeedback(f);
      })
      .catch((e) => { if (groupRef.current === g) setFeedbackError(String(e)); });
  }

  /** A command's (or a check's) answer: applied when it is the newest; when it is stale the stored
   *  list is read again, so the screen ends on the stored state. */
  function answered(token: number, f: FeedbackCard[]) {
    if (groupRef.current !== groupId) return;
    setFeedbackError(null);
    const fate = seq.current.offer(token, "command");
    if (fate === "apply") setFeedback(f);
    else if (fate === "reload") loadList();
  }

  useEffect(() => { loadList(); }, [groupId, reloadKey]); // eslint-disable-line react-hooks/exhaustive-deps

  // One check of GitHub when the screen opens (or the project changes), one at each "↻ Refresh".
  const clicked = useRef(false);
  useEffect(() => {
    let cancelled = false;
    const screen = !clicked.current;
    clicked.current = false;
    const token = seq.current.next();
    invoke<FeedbackCard[]>("feedback_refresh", { groupId, screen })
      .then((f) => { if (!cancelled) answered(token, f); })
      .catch((e) => { if (!cancelled && groupRef.current === groupId) setFeedbackError(String(e)); });
    return () => { cancelled = true; };
  }, [groupId, refresh]);

  useEffect(() => {
    if (focusFeature === null || cards === null) return;
    const card = cards.find((c) => c.feature === focusFeature);
    if (card !== undefined) {
      document.querySelector(`[data-testid="pull-card-${card.slug}"]`)?.scrollIntoView({ block: "start" });
    }
    onFocused?.();
  }, [focusFeature, cards]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    let cancelled = false;
    setStates([]);
    setStatesError(null);
    invoke<PullState[]>("pull_states", { groupId })
      .then((s) => { if (!cancelled && groupRef.current === groupId) setStates(s); })
      .catch((e) => { if (!cancelled && groupRef.current === groupId) setStatesError(String(e)); });
    return () => { cancelled = true; };
  }, [groupId, refresh]);

  const shown = statesError !== null ? failedStates(cards ?? [], statesError) : states;

  return (
    <div className="pulls">
      <div className="pulls-head">
        <h2>Pull requests</h2>
        <button onClick={() => { clicked.current = true; setRefresh((n) => n + 1); }}>↻ Refresh</button>
      </div>
      {allFailed(shown) && <p className="muted">Couldn't reach GitHub. Showing saved details.</p>}
      {listError !== null && <p className="alert" role="alert">{listError}</p>}
      {feedbackError !== null && <p className="alert" role="alert">{feedbackError}</p>}
      {listError === null && cards !== null && cards.length === 0 && (
        <p className="muted">No pull requests yet. Mezkaa opens one per repo when a feature's tickets are all merged or parked.</p>
      )}
      {(cards ?? []).map((card) => (
        <div className="pull-card" key={card.slug} data-testid={`pull-card-${card.slug}`}>
          <div className="pull-card-head">
            <strong>{card.feature}</strong>
            <span className="muted">{openedText(card)}</span>
          </div>
          {card.rows.map((row, i) => {
            const s = row.url !== null ? stateOf(shown, row.url) : undefined;
            const label = row.unrecognised ? null : stateLabel(s?.state);
            const parkedIds = card.tickets.filter((t) => t.parked).map((t) => t.id).join(", ");
            return (
              <div className="pull-row" key={`${row.url ?? row.component}-${i}`}>
                <span className="pull-comp">{row.component}</span>
                {row.unrecognised ? (
                  <span className="muted">Unrecognised PR link</span>
                ) : row.url !== null ? (
                  <button className="pull-link" onClick={() => { void openUrl(row.url!).catch(() => {}); }}>
                    #{row.number ?? "?"}
                  </button>
                ) : null}
                {label && (
                  <span className={`pull-state-${label.tone}`} title={s?.state === "unknown" ? s.error ?? undefined : undefined}>
                    ● {label.text}
                  </span>
                )}
                {rowBits(row).map((b) => <span className="muted" key={b}>{b}</span>)}
                {row.incomplete === true && (
                  <span className="pull-incomplete" title={parkedIds || undefined}>⚠ Incomplete</span>
                )}
              </div>
            );
          })}
          {card.tickets.length > 0 && (
            <div className="pull-tickets">
              <span className="muted">Tickets:</span>
              {card.tickets.map((t) => (
                <span key={t.id} title={t.title}>
                  {ticketMark(t).split(` ${t.id}`)[0]}{" "}
                  <button className="pull-id" onClick={() => onOpenTicket(t.id)}>{t.id}</button>
                  {ticketMark(t).split(` ${t.id}`).slice(1).join(` ${t.id}`)}
                </span>
              ))}
            </div>
          )}
          {card.failed && (
            <div className="pull-failed">
              <span className="alert">{failedLine(card)}</span>
              {card.failed.report && <button onClick={() => setReport(card.failed!.report)}>Open report</button>}
              <button onClick={() => onOpenNotification("need:pr:" + card.slug)}>Open notification</button>
            </div>
          )}
          {(() => {
            const fb = feedback.find((f) => f.slug === card.slug);
            return fb !== undefined ? (
              <FeedbackBlock groupId={groupId} card={fb} begin={() => seq.current.next()} onCards={answered} onReload={loadList} onOpenNotification={onOpenNotification} />
            ) : null;
          })()}
        </div>
      ))}
      {report !== null && <ReportModal groupId={groupId} path={report} onClose={() => setReport(null)} />}
    </div>
  );
}
