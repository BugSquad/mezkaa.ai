import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { TrelloStatus } from "../../types";

// The Integrations side section: the Trello account connection only. Boards,
// lists and the import live in each component's Config (TrelloSources).
export default function TrelloIntegration() {
  const [status, setStatus] = useState<TrelloStatus | null>(null);
  const [key, setKey] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function refreshStatus() {
    try { setStatus(await invoke<TrelloStatus>("trello_status")); }
    catch (e) { setError(String(e)); }
  }

  useEffect(() => { void refreshStatus(); }, []);

  async function connect() {
    setBusy(true);
    setError(null);
    try {
      await invoke("trello_connect", { key: key.trim(), token: token.trim() });
      setKey("");
      setToken("");
      await refreshStatus();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function disconnect() {
    setBusy(true);
    setError(null);
    try {
      await invoke("trello_disconnect");
      await refreshStatus();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="integration-screen">
      {error && <div className="alert">{error}</div>}

      <section className="panel">
        <h2>Trello</h2>
        {status?.connected ? (
          <div>
            <p className="muted">Connected{status.member ? ` as ${status.member}` : ""}.</p>
            <button className="ghost" onClick={disconnect} disabled={busy}>Disconnect</button>
          </div>
        ) : (
          <div>
            <p className="muted">
              Paste a Trello API key and token to connect.{" "}
              <a className="md-link" href="https://trello.com/app-key" target="_blank" rel="noreferrer">
                Get them here
              </a>.
            </p>
            <label className="field-label">API key</label>
            <input className="path-input" value={key} onChange={(e) => setKey(e.currentTarget.value)} />
            <label className="field-label" style={{ marginTop: 12 }}>Token</label>
            <input className="path-input" value={token} onChange={(e) => setToken(e.currentTarget.value)} />
            <div className="field-row" style={{ marginTop: 16 }}>
              <button className="primary" onClick={connect} disabled={busy || !key.trim() || !token.trim()}>
                {busy ? "Testing…" : "Test connection"}
              </button>
            </div>
          </div>
        )}
      </section>

      {status?.connected && (
        <p className="muted" style={{ marginTop: 12 }}>Pick a board and import its tickets in a component's Config.</p>
      )}
    </div>
  );
}
