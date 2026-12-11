import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useCopied } from "../chat/useCopied";
import { accepts, canOpen, pairedLine, panelOf, waitingLine } from "./telegram";
import type { TgView } from "./telegram";
import "./telegram.css";

const nowSecs = () => Math.floor(Date.now() / 1000);

// Settings → General → Telegram: connect a bot, pair the phone, alerts on or off, a test message.
export default function TelegramSection() {
  const [view, setView] = useState<TgView | null>(null);
  const [now, setNow] = useState(nowSecs());
  const [token, setToken] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [testMsg, setTestMsg] = useState<string | null>(null);
  const [verdict, setVerdict] = useState<string | null>(null);
  const [copied, copy] = useCopied();
  const testTimer = useRef<number | undefined>(undefined);

  // Numbers for reads and events (see `accepts`).
  const counter = useRef(0);
  const applied = useRef(0);

  const refresh = useCallback(async () => {
    const started = ++counter.current;
    try {
      const v = await invoke<TgView>("telegram_state");
      if (accepts(applied.current, started)) {
        applied.current = started;
        setView(v);
      }
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    let gone = false;
    void refresh();
    const un = listen<TgView>("telegram-state", (e) => {
      if (gone) return;
      applied.current = ++counter.current;
      setView(e.payload);
    });
    return () => {
      gone = true;
      void un.then((f) => f()).catch(() => {});
      window.clearTimeout(testTimer.current);
    };
  }, [refresh]);

  // The waiting line re-renders each 30 seconds.
  useEffect(() => {
    const id = window.setInterval(() => setNow(nowSecs()), 30000);
    return () => window.clearInterval(id);
  }, []);

  // Runs a command. Its own answer is never shown: the state is read afresh once it settles.
  const act = useCallback(async (cmd: string, args?: Record<string, unknown>) => {
    setError(null);
    setBusy(true);
    try {
      await invoke(cmd, args);
    } catch (e) {
      setError(String(e));
    }
    await refresh();
    setBusy(false);
  }, [refresh]);

  async function connect() {
    const t = token.trim();
    setToken("");
    await act("telegram_connect", { token: t });
  }

  async function sendTest() {
    setError(null);
    setTestMsg(null);
    setBusy(true);
    let msg: string;
    try {
      await invoke("telegram_test");
      msg = "Sent";
    } catch (e) {
      msg = String(e);
    }
    setBusy(false);
    setTestMsg(msg);
    window.clearTimeout(testTimer.current);
    testTimer.current = window.setTimeout(() => setTestMsg(null), 3000);
  }

  async function inertCheck() {
    setError(null);
    setVerdict(null);
    setBusy(true);
    try {
      setVerdict(await invoke<string>("telegram_inert_check"));
    } catch (e) {
      setVerdict(String(e));
    }
    setBusy(false);
  }

  async function openLink(link: string) {
    setError(null);
    try {
      await openUrl(link);
    } catch (e) {
      setError(String(e));
    }
  }

  const panel = view ? panelOf(view, now) : null;

  return (
    <>
      <h2>Telegram</h2>
      <p className="muted">Alerts and questions on your phone. Messages pass through Telegram's servers.</p>
      <div className="form-stack">
        {view && panel === "connect" && (
          <div className="form-group">
            <ol className="tg-steps">
              <li>In Telegram, open @BotFather, send /newbot and follow its steps.</li>
              <li>Paste the token it gives you:</li>
            </ol>
            <div className="tg-token-row">
              <input
                className="path-input"
                type="password"
                aria-label="Bot token"
                value={token}
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => setToken(e.currentTarget.value)}
              />
              <button className="primary" onClick={connect} disabled={busy || !token.trim()}>
                Connect
              </button>
            </div>
          </div>
        )}
        {view && panel === "link" && (
          <>
            <p>Bot: @{view.bot}</p>
            <div className="form-group">
              <p className="muted">Open this link on your phone, or press the button, then press Start:</p>
              <code className="tg-link">{view.link}</code>
              <div className="form-actions">
                {canOpen(view.link) && (
                  <button className="primary" onClick={() => void openLink(view.link!)} disabled={busy}>
                    Open Telegram
                  </button>
                )}
                <button className="ghost" onClick={() => view.link && copy(view.link)} disabled={busy}>
                  {copied ? "Copied" : "Copy link"}
                </button>
              </div>
              <p className="muted small">{waitingLine(view, now)}</p>
            </div>
            <div className="form-actions">
              <button className="ghost" onClick={() => void act("telegram_new_link")} disabled={busy}>New link</button>
              <button className="ghost" onClick={() => void act("telegram_disconnect")} disabled={busy}>Disconnect</button>
            </div>
          </>
        )}
        {view && panel === "expired" && (
          <>
            <div className="form-group">
              <p>Bot: @{view.bot}</p>
              <p className="muted">The link has expired.</p>
            </div>
            <div className="form-actions">
              <button className="primary" onClick={() => void act("telegram_new_link")} disabled={busy}>New link</button>
              <button className="ghost" onClick={() => void act("telegram_disconnect")} disabled={busy}>Disconnect</button>
            </div>
          </>
        )}
        {view && panel === "paired" && (
          <>
            <p className="tg-status">
              <span className="tg-dot" />
              <span>{pairedLine(view)}</span>
            </p>
            <label className="form-check">
              <input
                type="checkbox"
                checked={view.alerts}
                disabled={busy}
                onChange={(e) => void act("telegram_set_alerts", { on: e.currentTarget.checked })}
              />
              Send alerts to Telegram
            </label>
            <div className="form-actions">
              <button className="primary" onClick={() => void sendTest()} disabled={busy}>Send a test message</button>
              <button className="ghost" onClick={() => void act("telegram_disconnect")} disabled={busy}>Disconnect</button>
              {testMsg && <span className="muted small">{testMsg}</span>}
            </div>
            {view.dev && (
              <div className="form-group">
                <div className="form-actions">
                  <button className="ghost" onClick={() => void inertCheck()} disabled={busy}>Send the link-safety sample</button>
                </div>
                {verdict && <p className="tg-answer muted">{verdict}</p>}
              </div>
            )}
          </>
        )}
        {view?.trouble && <p className="tg-error">{view.trouble}</p>}
        {error && <p className="tg-error">{error}</p>}
      </div>
    </>
  );
}
