import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import type { FeedbackCard, PointView, RoundView, SendResult, ShotView } from "../types";
import {
  ADDING_LINE,
  CHOOSE_SHOT,
  EARLIER_LABEL,
  INCLUDE_LABEL,
  SHOTS_LIMIT_LINE,
  SHOT_MAX_BYTES,
  SHOW_IN_FULL,
  SHOW_LESS,
  STAGING_LINE,
  SHOT_TOO_BIG,
  addRefusal,
  checkedText,
  closedLine,
  dropInside,
  manyComponents,
  parkedNeedId,
  pointContext,
  pointWhere,
  pointWho,
  roundAction,
  roundLine,
  removeLabel,
  roundsNewestFirst,
  sendLabel,
  sendOff,
  shotRoom,
  shownIds,
} from "./feedback";

interface Props {
  groupId: number;
  card: FeedbackCard;
  /** Numbers a request as it is issued; its answer goes back with that number. */
  begin: () => number;
  /** The cards a request answered with (the screen drops them when a later request was already applied). */
  onCards: (token: number, cards: FeedbackCard[]) => void;
  /** Reads the stored list again (after a Send or a Start now). */
  onReload: () => void;
  onOpenNotification: (needId: string) => void;
}

interface RowProps {
  p: PointView;
  many: boolean;
  clamp: boolean;
  /** Present on a new point only: its checkbox. */
  check?: { disabled: boolean; onChange: (ticked: boolean) => void };
  actions?: React.ReactNode;
  /** Replaces the text (an edit form). */
  editor?: React.ReactNode;
  testid?: string;
}

/** One point as a compact row: a head line (checkbox, who, where, actions), then the text and the
 *  shots' names under the author's name. Plain text nodes only (no markdown, no link, no picture). */
function PointRow({ p, many, clamp, check, actions, editor, testid }: RowProps) {
  const [full, setFull] = useState(false);
  const where = pointWhere(p);
  const earlier = pointContext(p);
  return (
    <div className={`fb-point${check ? " fb-point-checked" : ""}`} data-testid={testid}>
      <div className="fb-point-head">
        {check && (
          <input
            className="fb-check"
            type="checkbox"
            aria-label={INCLUDE_LABEL}
            checked={p.ticked}
            disabled={check.disabled}
            onChange={(e) => check.onChange(e.target.checked)}
          />
        )}
        <span className="fb-who">
          {pointWho(p, many)}
          {where !== null && <span className="muted-text"> · {where}</span>}
        </span>
        {actions !== undefined && <span className="fb-actions">{actions}</span>}
      </div>
      <div className="fb-point-body">
        {earlier !== null && (
          <span className="fb-context" data-open={full || !clamp}>
            <span className="muted-text">{EARLIER_LABEL}</span>
            <span className="fb-context-text">{earlier}</span>
          </span>
        )}
        {editor !== undefined ? (
          editor
        ) : clamp ? (
          <button className="fb-text" data-open={full} onClick={() => setFull((v) => !v)} title={full ? SHOW_LESS : SHOW_IN_FULL}>
            <span className="fb-text-span">{p.text}</span>
          </button>
        ) : (
          <span className="fb-text-plain">{p.text}</span>
        )}
        {p.shots.length > 0 && <span className="fb-shots muted-text">{p.shots.map((s) => s.name).join(", ")}</span>}
      </div>
    </div>
  );
}

export default function FeedbackBlock({ groupId, card, begin, onCards, onReload, onOpenNotification }: Props) {
  const [text, setText] = useState("");
  const [staged, setStaged] = useState<ShotView[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [sendLine, setSendLine] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // Screenshots being staged now, and the add's generation: an answer from before an Add is not a chip.
  const [staging, setStaging] = useState(0);
  const inFlight = useRef(0);
  const epoch = useRef(0);
  const adding = useRef(false);
  const [editing, setEditing] = useState<{ id: string; text: string } | null>(null);
  const [openRound, setOpenRound] = useState<Record<number, boolean>>({});
  const [dropOver, setDropOver] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const many = manyComponents(card);
  const closed = closedLine(card);
  const off = sendOff(card);
  const shownError = staging > 0 ? STAGING_LINE : error;

  // Latest values for the drop listener, which is registered once.
  const live = useRef({ staged, closed: closed !== null, groupId });
  live.current = { staged, closed: closed !== null, groupId };

  async function act(fn: () => Promise<FeedbackCard[]>) {
    setBusy(true);
    setError(null);
    setSendLine(null);
    try {
      const token = begin();
      onCards(token, await fn());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  /** Stages up to what still fits; the rest is refused in words. Each call counts as in flight until it answers. */
  function stage(calls: Array<() => Promise<ShotView>>) {
    if (adding.current) {
      setError(ADDING_LINE);
      return;
    }
    const { take, refused } = shotRoom(live.current.staged.length, inFlight.current, calls.length);
    setError(refused ? SHOTS_LIMIT_LINE : null);
    const mine = epoch.current;
    for (const call of calls.slice(0, take)) {
      inFlight.current += 1;
      setStaging(inFlight.current);
      call()
        .then((s) => { if (mine === epoch.current) setStaged((cur) => [...cur, s]); })
        .catch((e) => { if (mine === epoch.current) setError(String(e)); })
        .finally(() => { inFlight.current -= 1; setStaging(inFlight.current); });
    }
  }

  const stagePath = (path: string) => () => invoke<ShotView>("feedback_stage_shot_path", { groupId: live.current.groupId, path });

  async function pickShot() {
    try {
      const picked = await open({
        multiple: false,
        directory: false,
        title: CHOOSE_SHOT,
        filters: [{ name: "Pictures", extensions: ["png", "jpg", "jpeg"] }],
      });
      if (typeof picked === "string") stage([stagePath(picked)]);
    } catch (e) {
      setError(String(e));
    }
  }

  async function onPaste(e: React.ClipboardEvent<HTMLTextAreaElement>) {
    const file = Array.from(e.clipboardData.items)
      .filter((i) => i.kind === "file" && i.type.startsWith("image/"))
      .map((i) => i.getAsFile())
      .find((f) => f !== null);
    if (!file) return; // plain text pastes as usual
    e.preventDefault();
    if (file.size > SHOT_MAX_BYTES) {
      setError(SHOT_TOO_BIG);
      return;
    }
    stage([async () => {
      const data = Array.from(new Uint8Array(await file.arrayBuffer()));
      return invoke<ShotView>("feedback_stage_shot_bytes", { groupId, data });
    }]);
  }

  // A file dropped on this block: the web view's own drag-and-drop event.
  useEffect(() => {
    let un: (() => void) | null = null;
    let gone = false;
    getCurrentWebview()
      .onDragDropEvent((ev) => {
        const el = ref.current;
        if (!el || live.current.closed) return;
        const p = ev.payload;
        if (p.type === "leave") {
          setDropOver(false);
          return;
        }
        const inside = dropInside(p.position, window.devicePixelRatio || 1, el.getBoundingClientRect());
        if (p.type === "drop") {
          setDropOver(false);
          if (inside) stage(p.paths.map(stagePath));
        } else {
          setDropOver(inside);
        }
      })
      .then((f) => { if (gone) f(); else un = f; })
      .catch(() => {});
    return () => { gone = true; un?.(); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function add() {
    if (inFlight.current > 0) {
      setError(STAGING_LINE);
      return;
    }
    const refusal = addRefusal(text, staged.length);
    if (refusal !== null) {
      setError(refusal);
      return;
    }
    adding.current = true;
    await act(async () => {
      const cards = await invoke<FeedbackCard[]>("feedback_add_point", {
        groupId, slug: card.slug, text, shotIds: staged.map((s) => s.id),
      });
      setText("");
      setStaged([]);
      epoch.current += 1;
      return cards;
    });
    adding.current = false;
    setError((e) => (e === ADDING_LINE ? null : e));
  }

  async function send() {
    // The ids the block drew for this render: a comment gathered since stays new.
    const shown = shownIds(card);
    setBusy(true);
    setError(null);
    setSendLine(null);
    try {
      const r = await invoke<SendResult>("feedback_send", { groupId, slug: card.slug, shown });
      setSendLine(r.line);
    } catch (e) {
      setError(String(e));
      setBusy(false);
      return;
    }
    onReload();
    setBusy(false);
  }

  async function startNow() {
    setBusy(true);
    setError(null);
    setSendLine(null);
    try {
      const res = await invoke<SendResult>("feedback_start_now", { groupId, slug: card.slug });
      setSendLine(res.line);
    } catch (e) {
      setError(String(e));
      setBusy(false);
      return;
    }
    onReload();
    setBusy(false);
  }

  function roundRow(r: RoundView) {
    const action = roundAction(r);
    const isOpen = openRound[r.n] === true;
    return (
      <div className="fb-round" key={r.n} data-testid={`feedback-round-${card.slug}-${r.n}`}>
        <div className="form-actions fb-round-line">
          <button className="fb-link" aria-expanded={isOpen} onClick={() => setOpenRound((m) => ({ ...m, [r.n]: !isOpen }))}>
            {isOpen ? "▾" : "▸"} {roundLine(r)}
          </button>
          {action === "start" && <button className="fb-btn" disabled={busy} onClick={() => void startNow()}>Start now</button>}
          {action === "notification" && <button className="fb-btn" onClick={() => onOpenNotification(parkedNeedId(r.ticket))}>Open notification</button>}
        </div>
        {isOpen && (
          <div className="fb-points fb-round-points">
            {r.points.map((p) => (
              <PointRow key={p.id} p={p} many={many} clamp={false} />
            ))}
          </div>
        )}
      </div>
    );
  }

  function pointRow(p: PointView) {
    const typed = p.source === "app";
    const isEditing = editing !== null && editing.id === p.id;
    const editor = isEditing ? (
      <div className="form-field">
        <textarea
          className="fb-textarea"
          rows={3}
          value={editing.text}
          onChange={(e) => setEditing({ id: p.id, text: e.target.value })}
        />
        <div className="form-actions">
          <button
            className="fb-btn"
            disabled={busy}
            onClick={() => {
              const refusal = addRefusal(editing.text, p.shots.length);
              if (refusal !== null) { setError(refusal); return; }
              void act(async () => {
                const cards = await invoke<FeedbackCard[]>("feedback_edit_point", { groupId, id: p.id, text: editing.text });
                setEditing(null);
                return cards;
              });
            }}
          >Save</button>
          <button className="fb-btn" onClick={() => setEditing(null)}>Cancel</button>
        </div>
      </div>
    ) : undefined;
    const actions = isEditing ? undefined : typed ? (
      <>
        <button className="fb-btn fb-btn-sm" disabled={busy} onClick={() => setEditing({ id: p.id, text: p.text })}>Edit</button>
        <button className="fb-btn fb-btn-sm" disabled={busy} onClick={() => void act(() => invoke<FeedbackCard[]>("feedback_delete_point", { groupId, id: p.id }))}>Delete</button>
      </>
    ) : (
      <button className="fb-btn fb-btn-sm" disabled={busy} onClick={() => void act(() => invoke<FeedbackCard[]>("feedback_ignore", { groupId, id: p.id, ignored: true }))}>Ignore</button>
    );
    return (
      <PointRow
        key={p.id}
        p={p}
        many={many}
        clamp
        testid={`feedback-point-${p.id}`}
        check={{ disabled: busy, onChange: (ticked) => void act(() => invoke<FeedbackCard[]>("feedback_tick", { groupId, id: p.id, ticked })) }}
        actions={actions}
        editor={editor}
      />
    );
  }

  return (
    <div className={`fb-block${dropOver ? " fb-drop" : ""}`} ref={ref} data-testid={`feedback-block-${card.slug}`}>
      <div className="fb-head">
        <strong>Feedback</strong>
        <span className="muted-text">{checkedText(card, Date.now())}</span>
      </div>

      {card.rounds.length > 0 && <div className="form-group">{roundsNewestFirst(card.rounds).map(roundRow)}</div>}

      {closed !== null ? (
        <p className="fb-note">{closed}</p>
      ) : (
        <>
          <div className="form-group">
            <strong className="fb-sub">New · {card.new_points.length}</strong>
            {card.new_points.length > 0 && <div className="fb-points">{card.new_points.map(pointRow)}</div>}
            <div className="form-field fb-add">
              <textarea
                className="fb-textarea"
                data-testid="feedback-add"
                rows={2}
                placeholder="Add a point…"
                value={text}
                onChange={(e) => setText(e.target.value)}
                onPaste={(e) => void onPaste(e)}
              />
              {staged.length > 0 && (
                <div className="form-actions">
                  {staged.map((s) => (
                    <span className="fb-chip" key={s.id}>
                      {s.name}
                      <button className="fb-x" aria-label={removeLabel(s.name)} onClick={() => setStaged((cur) => cur.filter((x) => x.id !== s.id))}>×</button>
                    </span>
                  ))}
                </div>
              )}
              <div className="form-actions">
                <button className="fb-btn" disabled={busy} onClick={() => void pickShot()}>+ Screenshot</button>
                <button className="fb-btn" disabled={busy || staging > 0} data-testid="feedback-add-button" onClick={() => void add()}>Add</button>
              </div>
            </div>
            {shownError !== null && <p className="fb-error" role="alert">{shownError}</p>}
          </div>

          <div className="form-actions fb-send">
            <button className="fb-btn fb-btn-primary" disabled={busy || off !== null} data-testid="feedback-send" onClick={() => void send()}>
              {sendLabel(card)}
            </button>
            {off !== null && <span className="muted-text">{off}</span>}
          </div>
          {sendLine !== null && <p className="fb-note" data-testid="feedback-send-line">{sendLine}</p>}

          {card.ignored.length > 0 && (
            <details className="fb-ignored" data-testid="feedback-ignored">
              <summary>Ignored · {card.ignored.length}</summary>
              <div className="fb-points">
                {card.ignored.map((p) => (
                  <PointRow
                    key={p.id}
                    p={p}
                    many={many}
                    clamp={false}
                    testid={`feedback-point-${p.id}`}
                    actions={<button className="fb-btn fb-btn-sm" disabled={busy} onClick={() => void act(() => invoke<FeedbackCard[]>("feedback_ignore", { groupId, id: p.id, ignored: false }))}>Bring back</button>}
                  />
                ))}
              </div>
            </details>
          )}
          {card.left_out > 0 && <p className="muted-text">{card.left_out} older comments are not shown.</p>}
        </>
      )}
      {closed !== null && error !== null && <p className="fb-error" role="alert">{error}</p>}
    </div>
  );
}
