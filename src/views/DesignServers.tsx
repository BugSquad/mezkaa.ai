import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ENGINES, appFirstListing, engineRows, listFolder, type DesignServers as Store } from "./designServerRules";

// Settings → General → Design servers (design links spec §6.5): per engine, the MCP servers a
// worker on a ticket with design links may reach. The list is read when the box opens; it is
// listed again only on Refresh, or once when nothing is stored yet (Claude's listing is a real
// model call), and not again on a later open after that listing was refused.
export default function DesignServers({ projectPaths }: { projectPaths: string[] }) {
  const [store, setStore] = useState<Store | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const folder = listFolder(projectPaths);

  async function refresh(onOpen = false) {
    setRefreshing(true);
    setError(null);
    try {
      setStore(await invoke<Store>("design_servers_refresh", { projectPath: folder }));
    } catch (e) {
      // A refused listing on open is not tried again on the next open (the test copy refuses
      // every listing); the error shows once, Refresh and the ticks stay usable.
      if (onOpen) appFirstListing.refused();
      setError(String(e));
    } finally {
      setRefreshing(false);
    }
  }

  async function tick(engine: string, name: string, on: boolean) {
    setError(null);
    try {
      setStore(await invoke<Store>("design_servers_set_tick", { engine, name, on }));
    } catch (e) {
      setError(String(e));
    }
  }

  useEffect(() => {
    let gone = false;
    invoke<Store>("design_servers_get")
      .then((s) => {
        if (gone) return;
        setStore(s);
        if (appFirstListing.wanted(s)) void refresh(true);
      })
      .catch((e) => !gone && setError(String(e)));
    return () => {
      gone = true;
    };
    // Once per opening of Settings; Refresh lists again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <>
      <h2>Design servers</h2>
      <p className="muted">
        The MCP servers a worker may use on a ticket with design links; every other server stays off for it. A
        server named after a design tool starts ticked. Codex shows only the servers in its own config, not those of
        its apps or plugins.
      </p>
      <div className="form-stack">
        {ENGINES.map(({ id, label }) => {
          const rows = store ? engineRows(store, id) : [];
          const listingError = store?.[id]?.error;
          return (
            <div className="form-group" key={id}>
              <span className="field-label design-servers-engine">{label}</span>
              {rows.length === 0 && !listingError && (
                <span className="muted small">{store ? "No servers listed." : "Loading…"}</span>
              )}
              {rows.map((r) => (
                <label className={`form-check${r.listedNow ? "" : " design-server-gone"}`} key={r.name}>
                  <input type="checkbox" checked={r.ticked} onChange={(e) => void tick(id, r.name, e.currentTarget.checked)} />
                  <span>{r.name}</span>
                  {!r.listedNow && <span className="small">not listed now</span>}
                </label>
              ))}
              {listingError && <span className="bad small">{listingError}</span>}
            </div>
          );
        })}
        <div className="form-field">
          <div className="form-actions">
            <button className="primary" onClick={() => void refresh()} disabled={refreshing}>
              {refreshing ? "Listing…" : "Refresh"}
            </button>
          </div>
          <span className="field-hint">
            {folder
              ? "Lists in this project's first component folder, so its own servers show. Claude's listing is a short engine run."
              : "Lists in an empty folder; open a project tab to include a project's own servers. Claude's listing is a short engine run."}
          </span>
          {error && <span className="bad small">{error}</span>}
        </div>
      </div>
    </>
  );
}
