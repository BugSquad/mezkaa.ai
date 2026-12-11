import { Fragment, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openPath } from "@tauri-apps/plugin-opener";
import type { CheckSuggestion, Checks, EngineRoles, EngineRolesView, FenceState, Limits, OrchestratorSettings, ProjectConfig, EngineHealthCache } from "../types";
import TrelloSources from "./TrelloSources";
import TelegramSection from "../telegram/TelegramSection";
import DesignServers from "./DesignServers";
import { engineName } from "../shell/runScreen";

interface ToolStatus {
  name: string;
  command: string;
  category: string;
  found: boolean;
  version: string;
  note: string;
  docs_url: string;
  install_display: string;
  upgrade_display: string;
  requires_missing: string;
  supported: boolean;
}

interface InstallEvent {
  command: string;
  phase: "line" | "done" | "error";
  line: string;
  tool: ToolStatus | null;
}

interface Props {
  active: { name: string; root_path: string } | null;
  config: ProjectConfig | null;
  onSaved: (config: ProjectConfig) => void;
  // "global" (default) renders the four shared sections: Engine roles, Limits,
  // Engine sign-in and Machine check; "component" renders only the per-component
  // project editor (Name, Path and Advanced) and defers those to global Settings.
  scope?: "global" | "component";
  // Paths of every component of the active project: the Trello import uses them, and in
  // General the Design servers' Refresh lists in the first one (empty on the All tab).
  projectPaths?: string[];
}

// Text box content to a list: lines trimmed, empty lines dropped.
function toLines(text: string): string[] {
  return text.split("\n").map((l) => l.trim()).filter((l) => l !== "");
}

const ALL_ENGINES = ["claude", "codex", "agy"];

// `list` with `name` toggled, in ALL_ENGINES order.
function toggleIn(list: string[], name: string): string[] {
  const has = list.includes(name);
  return ALL_ENGINES.filter((e) => (e === name ? !has : list.includes(e)));
}

// How a global role reads in a project's "Use global (...)" option.
function globalLabel(value: string | string[] | undefined): string {
  const text = Array.isArray(value) ? value.join(", ") : value;
  return text ? text : "Default";
}

const MOHAWER_ENGINES = ALL_ENGINES;
const CODEX_MOHAWER_WARNING = "On Codex, Mohawer can read any file on this Mac, secrets included.";
const MOHAWER_NAMES: Record<string, string> = { claude: "Claude", codex: "Codex", agy: "Antigravity" };

// An empty global Mohawer reads as Claude.
function mohawerLabel(value: string | undefined): string {
  return MOHAWER_NAMES[value || "claude"] ?? (value as string);
}

// A number field that never saves a value the user did not type: while the
// text is empty or not a number, `onValue` is not called and the last valid
// value stays in the draft; leaving the field shows that value again.
function NumberInput({ value, onValue, min, step, integer }: {
  value: number;
  onValue: (n: number) => void;
  min?: number;
  step?: string;
  integer?: boolean;
}) {
  const [text, setText] = useState(String(value));
  useEffect(() => {
    setText((t) => (t.trim() !== "" && Number(t) === value ? t : String(value)));
  }, [value]);
  return (
    <input
      className="path-input"
      type="number"
      min={min}
      step={step}
      value={text}
      onChange={(e) => {
        const raw = e.currentTarget.value;
        setText(raw);
        if (raw.trim() === "") return;
        let n = Number(raw);
        if (!Number.isFinite(n)) return;
        if (integer) n = Math.floor(n);
        if (min !== undefined) n = Math.max(min, n);
        onValue(n);
      }}
      onBlur={() => setText(String(value))}
    />
  );
}

// Antigravity's safety check for the installed version, with "Check again"; polls while a
// check runs. The model ids are the ones `agy models` lists.
function AntigravityFence() {
  const [fence, setFence] = useState<FenceState | null>(null);
  const [models, setModels] = useState<string[] | null>(null);
  const [msg, setMsg] = useState<string | null>(null);

  const load = (poll = false) => invoke<FenceState>("agy_fence_state").then((f) => { setFence(f); if (poll) setMsg(null); }).catch((e) => setMsg(String(e)));
  useEffect(() => {
    void load();
    invoke<string[]>("engine_models", { engine: "agy" }).then(setModels).catch(() => setModels([]));
  }, []);
  useEffect(() => {
    if (!fence?.checking) return;
    const t = setInterval(() => void load(true), 2000);
    return () => clearInterval(t);
  }, [fence?.checking]);

  async function again() {
    setMsg(null);
    try {
      await invoke("agy_fence_check");
    } catch (e) {
      setMsg(String(e));
    }
    void load();
  }

  const line = !fence
    ? "Reading…"
    : fence.checking
      ? "Checking…"
      : fence.failed
        ? `Failed${fence.version ? ` on ${fence.version}` : ""}: ${fence.failed}`
        : fence.ok && fence.version
          ? `Passed on ${fence.version}`
          : fence.could_not_run
            ? `Could not run: ${fence.could_not_run}`
            : fence.version
              ? `Not run yet on ${fence.version}`
              : "Antigravity is not installed.";
  return (
    <>
      <h2>Antigravity</h2>
      <div className="form-field">
        <span className="field-label">Safety check</span>
        <span className={fence?.failed ? "bad" : fence?.ok ? "ok" : "muted"}>{line}</span>
        <span className="field-hint">Mezkaa tests that Antigravity keeps to its rules before it lets it run. It repeats the test when the version changes.</span>
        <div className="form-actions">
          <button className="primary" onClick={() => void again()} disabled={!fence?.version || fence.checking}>{fence?.ok || fence?.failed ? "Check again" : "Run safety check"}</button>
        </div>
        {msg && <span className="muted small">{msg}</span>}
      </div>
      {models && models.length > 0 && (
        <div className="form-field">
          <span className="field-label">Models</span>
          <span className="mono small">{models.join(", ")}</span>
          <span className="field-hint">What Antigravity lists. Mezkaa does not pick one: it uses Antigravity's default.</span>
        </div>
      )}
    </>
  );
}

export default function Settings({ active, config, onSaved, scope = "global", projectPaths = [] }: Props) {
  const [draft, setDraft] = useState<ProjectConfig | null>(config);
  const [saving, setSaving] = useState(false);
  const [saveMsg, setSaveMsg] = useState<string | null>(null);

  // The Checks boxes keep their own text so typing a newline is not eaten;
  // the draft gets the cleaned list on every change.
  const [commandsText, setCommandsText] = useState("");
  const [initText, setInitText] = useState("");
  const [copyText, setCopyText] = useState("");
  const [suggestions, setSuggestions] = useState<CheckSuggestion[]>([]);

  const [tools, setTools] = useState<ToolStatus[] | null>(null);
  const [checking, setChecking] = useState(false);
  // Which tool is installing right now — only one at a time, so two `brew`
  // invocations can't contend for the same lock.
  const [installing, setInstalling] = useState<string | null>(null);
  // The listener below is registered once (empty deps) so it closes over the
  // initial `installing` value forever; a ref gives it the live value to
  // filter a stale run's events away from the current row, same pattern as
  // `qcStoryRef` in App.tsx.
  const installingRef = useRef<string | null>(null);
  const [logFor, setLogFor] = useState<string | null>(null);
  const [log, setLog] = useState<string[]>([]);
  const [confirm, setConfirm] = useState<{ tool: ToolStatus; upgrade: boolean } | null>(null);
  const logRef = useRef<HTMLDivElement | null>(null);

  // A multi-minute install prints far more than the pane's fixed height can
  // show — keep the tail in view instead of freezing on the first ~10 lines.
  useEffect(() => {
    if (logRef.current) {
      logRef.current.scrollTop = logRef.current.scrollHeight;
    }
  }, [log]);

  // The global Engine roles; a project's empty role inherits these.
  const [engineRoles, setEngineRoles] = useState<EngineRoles | null>(null);
  const [geminiNote, setGeminiNote] = useState<string | null>(null);
  const [rolesMsg, setRolesMsg] = useState<string | null>(null);

  // The global Limits: one set for every project and run.
  const [limits, setLimits] = useState<Limits | null>(null);
  const [limitsMsg, setLimitsMsg] = useState<string | null>(null);
  // Not part of the limits: saved on change.
  const [keepAwake, setKeepAwake] = useState<boolean>(true);
  const [awakeMsg, setAwakeMsg] = useState<string | null>(null);

  const [health, setHealth] = useState<EngineHealthCache | null>(null);
  const [probing, setProbing] = useState(false);

  useEffect(() => {
    invoke<EngineRolesView>("get_engine_roles")
      .then((v) => {
        const { gemini_dropped: _d, gemini_note: note, ...roles } = v;
        setEngineRoles(roles);
        setGeminiNote(note);
      }).catch((e) => setRolesMsg(String(e)));
    invoke<Limits>("get_limits").then(setLimits).catch((e) => setLimitsMsg(String(e)));
    invoke<boolean>("get_keep_awake").then(setKeepAwake).catch((e) => setAwakeMsg(String(e)));
    // Show last-known engine health without re-probing (a probe costs a real call).
    invoke<EngineHealthCache | null>("get_engine_health").then(setHealth).catch(() => {});
  }, []);


  // Install progress. Registered once; filtered by `installingRef` so a line
  // from a run this row has navigated past (or a stale background thread
  // outliving a remount) can never land under the wrong row.
  useEffect(() => {
    const un = listen<InstallEvent>("tool-install-progress", (e) => {
      const p = e.payload;
      if (p.command !== installingRef.current) return;
      if (p.phase === "line") {
        setLog((prev) => [...prev, p.line]);
        return;
      }
      if (p.phase === "done") {
        if (p.tool) {
          const updated = p.tool;
          setTools((prev) =>
            prev ? prev.map((t) => (t.command === updated.command ? updated : t)) : prev,
          );
        }
        setLog((prev) => [...prev, "✓ done"]);
        // A just-installed prerequisite (e.g. Node.js) can unblock other rows
        // whose `requires_missing` was computed at probe time — re-probe
        // everything rather than trust only the single row just patched above.
        void runDoctor();
      } else {
        setLog((prev) => [...prev, `✗ ${p.line}`]);
      }
      installingRef.current = null;
      setInstalling(null);
    });
    return () => { void un.then((f) => f()); };
  }, []);

  async function startInstall(tool: ToolStatus, upgrade: boolean) {
    setConfirm(null);
    installingRef.current = tool.command;
    setInstalling(tool.command);
    setLogFor(tool.command);
    setLog([]);
    try {
      await invoke("install_tool", { command: tool.command, upgrade });
    } catch (e) {
      // Synchronous rejection (unknown tool, missing prerequisite) — no run started.
      setLog([`✗ ${String(e)}`]);
      installingRef.current = null;
      setInstalling(null);
    }
  }

  async function probeEngines() {
    setProbing(true);
    try {
      setHealth(await invoke<EngineHealthCache>("probe_engine_auth"));
    } finally {
      setProbing(false);
    }
  }



  function patchRoles(p: Partial<EngineRoles>) {
    setEngineRoles((r) => (r ? { ...r, ...p } : r));
  }

  async function saveEngineRoles() {
    if (!engineRoles) return;
    setRolesMsg(null);
    try {
      await invoke("set_engine_roles", { roles: engineRoles });
      setRolesMsg("Saved.");
    } catch (e) {
      setRolesMsg(String(e));
    }
  }

  const RESEARCH_ENGINES = ALL_ENGINES;
  const globalBahesNaqedSame = !!engineRoles && engineRoles.bahes !== "" && engineRoles.bahes === engineRoles.naqed;
  const globalSameEngine =
    !!engineRoles && engineRoles.orchestrator !== "" && engineRoles.orchestrator === engineRoles.munazir;

  useEffect(() => {
    setDraft(config);
    setSaveMsg(null);
    setCommandsText((config?.checks?.commands ?? []).join("\n"));
    setInitText((config?.checks?.init ?? []).join("\n"));
    setCopyText((config?.checks?.copy ?? []).join("\n"));
  }, [config]);

  // What Mezkaa found in the component's folder; component scope only.
  const rootPath = active?.root_path;
  useEffect(() => {
    setSuggestions([]);
    if (scope !== "component" || !rootPath) return;
    let cancelled = false;
    invoke<CheckSuggestion[]>("suggest_checks", { rootPath })
      .then((s) => { if (!cancelled) setSuggestions(s); })
      .catch(() => { if (!cancelled) setSuggestions([]); });
    return () => { cancelled = true; };
  }, [scope, rootPath]);

  async function runDoctor() {
    setChecking(true);
    try {
      setTools(await invoke<ToolStatus[]>("preflight"));
    } finally {
      setChecking(false);
    }
  }

  // Where a blocked row's prerequisite can actually be gotten from. Homebrew has
  // no row of its own in the doctor table, so it needs a hardcoded destination;
  // any other prerequisite (e.g. npm) is itself a row, so its own docs_url is it.
  function prereqLink(requires: string): { label: string; url: string } | null {
    if (requires === "brew") return { label: "Install Homebrew", url: "https://brew.sh" };
    const spec = tools?.find((x) => x.command === requires);
    return spec?.docs_url ? { label: `Install ${spec.name}`, url: spec.docs_url } : null;
  }

  function patch(p: Partial<ProjectConfig>) {
    setDraft((d) => (d ? { ...d, ...p } : d));
  }

  const checks: Checks = { copy: [], init: [], commands: [], timeout_mins: 20, ...draft?.checks };
  function patchChecks(p: Partial<Checks>) {
    patch({ checks: { ...checks, ...p } });
  }

  const orch: OrchestratorSettings = {
    engine: "", munazir: "", mohawer: "", bahes: "", naqed: "", implementers: [], reviewers: [], debate_rounds: 1, repair_rounds: 1, max_repairs: 3, replan: true,
    ...draft?.orchestrator,
  };
  // This project's Orchestrator and Munazir after inheriting the global ones.
  const projOrchestrator = orch.engine || engineRoles?.orchestrator || "";
  const projSameEngine = projOrchestrator !== "" && projOrchestrator === (orch.munazir || engineRoles?.munazir || "");
  const projBahesNaqedSame = (orch.bahes || engineRoles?.bahes || "") !== "" && (orch.bahes || engineRoles?.bahes || "") === (orch.naqed || engineRoles?.naqed || "");
  function patchOrch(p: Partial<OrchestratorSettings>) {
    patch({ orchestrator: { ...orch, ...p } });
  }


  async function save() {
    if (!draft || !active) return;
    setSaving(true);
    setSaveMsg(null);
    try {
      await invoke("save_project_config", { rootPath: active.root_path, config: draft });
      onSaved(draft);
      setSaveMsg("Saved.");
    } catch (e) {
      setSaveMsg(String(e));
    } finally {
      setSaving(false);
    }
  }

  async function saveLimits() {
    if (!limits) return;
    setLimitsMsg(null);
    try {
      await invoke("set_limits", { limits });
      setLimitsMsg("Saved.");
    } catch (e) {
      setLimitsMsg(String(e));
    }
  }

  async function saveKeepAwake(on: boolean) {
    setAwakeMsg(null);
    try {
      await invoke("set_keep_awake", { on });
      setKeepAwake(on);
    } catch (e) {
      setAwakeMsg(String(e));
    }
  }

  function patchLimits(p: Partial<Limits>) {
    setLimits((l) => (l ? { ...l, ...p } : l));
  }

  const body = (
    <section className="panel settings-body">
      {/* Global Settings renders its own "⚙ Settings" header (in App.tsx) and
          skips the per-component config block below. Component scope wraps this
          body in a fixed header + scroll region (see the return at the end). */}
      {draft && (
        <div className="config-editor">
          <h2>Project config</h2>

          <label className="field-label">Name</label>
          <input
            className="path-input"
            value={draft.name}
            onChange={(e) => patch({ name: e.currentTarget.value })}
          />

          <label className="field-label">Path</label>
          <div className="path-row">
            <div className="path-display mono small">{active?.root_path ?? "—"}</div>
            {active?.root_path && (
              <button
                className="ghost path-open"
                title="Open folder"
                onClick={() => { openPath(active.root_path).catch(() => { /* open is best-effort */ }); }}
              >
                ↗
              </button>
            )}
          </div>
          <span className="field-hint">The component's repository path on disk.</span>

          {active && scope === "component" && (
            <TrelloSources
              key={active.root_path}
              componentPath={active.root_path}
              componentLabel={active.name}
            />
          )}

          {active && scope === "component" && (
            <div className="trello-section">
              <h2>Checks</h2>
              <p className="muted">
                Mezkaa runs these in each story's worktree after the engine finishes. A story is done only when they all pass.
              </p>
              {checks.commands.length === 0 && (
                suggestions.length > 0 ? (
                  <div>
                    <p className="muted">No check commands yet. Mezkaa found:</p>
                    {suggestions.map((s) => (
                      <div key={s.command} className="small">
                        {s.found} → <span className="mono">{s.command}</span>
                      </div>
                    ))}
                    <button
                      className="ghost"
                      onClick={() => {
                        const cmds = suggestions.map((s) => s.command);
                        setCommandsText(cmds.join("\n"));
                        patchChecks({ commands: cmds });
                      }}
                    >
                      Use these
                    </button>
                  </div>
                ) : (
                  <p className="muted">
                    No check commands yet. Mezkaa could not tell how this project is built; type the commands that build and test it.
                  </p>
                )
              )}
              <label className="field-label">Commands (one per line)</label>
              <textarea
                className="path-input mono"
                rows={4}
                value={commandsText}
                onChange={(e) => {
                  const t = e.currentTarget.value;
                  setCommandsText(t);
                  patchChecks({ commands: toLines(t) });
                }}
              />
              <label className="field-label">Time limit per command (minutes)</label>
              <NumberInput integer min={1} value={checks.timeout_mins} onValue={(n) => patchChecks({ timeout_mins: n })} />
            </div>
          )}

          <details style={{ marginTop: 16 }}>
            <summary className="field-label">Advanced</summary>
          <label className="field-label">Engine roles (this project)</label>
          <p className="muted small" style={{ margin: "-2px 0 8px" }}>
            Overrides the global Engine roles in Settings for this project only.
          </p>
          <div className="role-group impl">
            <div className="role-group-head">
              <span className="role-group-title">Implementation</span>
              <span className="role-group-sub">building the code</span>
            </div>
          <div className="role-block">
              <label className="field-label role-label">Orchestrator</label>
            <select
              className="path-input"
              value={orch.engine}
              onChange={(e) => patchOrch({ engine: e.currentTarget.value })}
            >
              <option value="">Use global ({globalLabel(engineRoles?.orchestrator)})</option>
              {ALL_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
          </div>
          <div className="role-block">
              <label className="field-label role-label">Munazir <span className="role-ar">مناظر</span></label>
            <select
              className="path-input"
              value={orch.munazir}
              onChange={(e) => patchOrch({ munazir: e.currentTarget.value })}
            >
              <option value="">Use global ({globalLabel(engineRoles?.munazir)})</option>
              {ALL_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            {projSameEngine && (
              <div className="alert">
                Munazir on the same engine as the Orchestrator is weaker: it argues with itself in a fresh session
              </div>
            )}
          </div>
          </div>
          <div className="role-group research">
            <div className="role-group-head">
              <span className="role-group-title">Research</span>
              <span className="role-group-sub">the Roadmap and rival research</span>
            </div>
          <div className="role-block">
            <label className="field-label role-label">Bahes <span className="role-ar">باحث</span></label>
            <select
              className="path-input"
              value={orch.bahes}
              onChange={(e) => patchOrch({ bahes: e.currentTarget.value })}
            >
              <option value="">Use global ({globalLabel(engineRoles?.bahes)})</option>
              {RESEARCH_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            <span className="field-hint">Studies the project, drafts the Roadmap and researches rivals on the web. Default: the Orchestrator's engine.</span>
          </div>
          <div className="role-block">
            <label className="field-label role-label">Naqed <span className="role-ar">ناقد</span></label>
            <select
              className="path-input"
              value={orch.naqed}
              onChange={(e) => patchOrch({ naqed: e.currentTarget.value })}
            >
              <option value="">Use global ({globalLabel(engineRoles?.naqed)})</option>
              {RESEARCH_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            <span className="field-hint">Challenges Bahes's Roadmap draft. Default: Munazir's engine.</span>
            {projBahesNaqedSame && (
              <div className="alert">
                Naqed on the same engine as Bahes is weaker: it argues with itself in a fresh session
              </div>
            )}
          </div>
          </div>
          <div className="role-group team">
            <div className="role-group-head">
              <span className="role-group-title">Team and chat</span>
              <span className="role-group-sub">who writes, who reviews, who answers</span>
            </div>
          {(["reviewers", "implementers"] as const).map((role) => {
            const list = orch[role];
            const options = ALL_ENGINES;
            return (
              <div className="role-block" key={role}>
                <label className="field-label role-label">{role === "implementers" ? "Implementers" : "Reviewers"}</label>
                <label className="check">
                  <input
                    type="checkbox"
                    checked={list.length === 0}
                    onChange={(e) => patchOrch({ [role]: e.currentTarget.checked ? [] : options })}
                  />{" "}
                  Use global ({globalLabel(engineRoles?.[role])})
                </label>
                {list.length > 0 && (
                  <div className="field-row">
                    {options.map((name) => (
                      <label key={name} className="check">
                        <input
                          type="checkbox"
                          checked={list.includes(name)}
                          disabled={list.length === 1 && list.includes(name)}
                          onChange={() => patchOrch({ [role]: toggleIn(list, name) })}
                        />{" "}
                        {engineName(name)}
                      </label>
                    ))}
                  </div>
                )}
                <span className="field-hint">
                  {role === "implementers"
                    ? "Engines that write, fix and repair this project's code."
                    : "Engines that review this project's code; never the story's author while another reviewer exists."}
                </span>
              </div>
            );
          })}
          <div className="role-block">
            <label className="field-label role-label">Mohawer <span className="role-ar">محاور</span> (chat)</label>
            <select
              className="path-input"
              value={orch.mohawer}
              onChange={(e) => patchOrch({ mohawer: e.currentTarget.value })}
            >
              <option value="">Use global ({mohawerLabel(engineRoles?.mohawer)})</option>
              {MOHAWER_ENGINES.map((eng) => <option key={eng} value={eng}>{MOHAWER_NAMES[eng]}</option>)}
            </select>
            <span className="field-hint">Answers in Chat. Reads the project; never changes it.</span>
            {(orch.mohawer || engineRoles?.mohawer) === "codex" && <span className="field-hint">{CODEX_MOHAWER_WARNING}</span>}
          </div>
          </div>
          {scope === "component" && (
            <>
              <label className="field-label">Setup commands (run once in a fresh worktree)</label>
              <textarea
                className="path-input mono"
                rows={3}
                value={initText}
                onChange={(e) => {
                  const t = e.currentTarget.value;
                  setInitText(t);
                  patchChecks({ init: toLines(t) });
                }}
              />
              <label className="field-label">Files to copy into each worktree</label>
              <textarea
                className="path-input mono"
                rows={3}
                value={copyText}
                onChange={(e) => {
                  const t = e.currentTarget.value;
                  setCopyText(t);
                  patchChecks({ copy: toLines(t) });
                }}
              />
            </>
          )}
          </details>
        </div>
      )}

      {scope !== "component" && (
      <>
      <h2>Engine roles</h2>
      <p className="muted">
        Who does what in a build run and on the Roadmap. A project can override any role in its config under Advanced;
        an empty role uses the default.
      </p>
      {engineRoles && (
        <>
          {geminiNote && <p className="muted">{geminiNote}</p>}
          <div className="role-group impl">
            <div className="role-group-head">
              <span className="role-group-title">Implementation</span>
              <span className="role-group-sub">building the code</span>
            </div>
          <div className="role-block">
              <label className="field-label role-label">Orchestrator</label>
            <select
              className="path-input"
              value={engineRoles.orchestrator}
              onChange={(e) => patchRoles({ orchestrator: e.currentTarget.value })}
            >
              <option value="">Default</option>
              {ALL_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            <span className="field-hint">Plans the run, rules on decisions, is consulted on blockers, and writes the Roadmap's tickets. Default: the first signed-in engine.</span>
          </div>
          <div className="role-block">
              <label className="field-label role-label">Munazir <span className="role-ar">مناظر</span></label>
            <select
              className="path-input"
              value={engineRoles.munazir}
              onChange={(e) => patchRoles({ munazir: e.currentTarget.value })}
            >
              <option value="">Default</option>
              {ALL_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            <span className="field-hint">Argues against the Orchestrator's rulings and challenges the Roadmap's tickets. Default: another signed-in engine.</span>
            {globalSameEngine && (
              <div className="alert">
                Munazir on the same engine as the Orchestrator is weaker: it argues with itself in a fresh session
              </div>
            )}
          </div>
          </div>
          <div className="role-group research">
            <div className="role-group-head">
              <span className="role-group-title">Research</span>
              <span className="role-group-sub">the Roadmap and rival research</span>
            </div>
          <div className="role-block">
            <label className="field-label role-label">Bahes <span className="role-ar">باحث</span></label>
            <select
              className="path-input"
              value={engineRoles.bahes}
              onChange={(e) => patchRoles({ bahes: e.currentTarget.value })}
            >
              <option value="">Default</option>
              {RESEARCH_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            <span className="field-hint">Studies the project, drafts the Roadmap and researches rivals on the web. Default: the Orchestrator's engine.</span>
          </div>
          <div className="role-block">
            <label className="field-label role-label">Naqed <span className="role-ar">ناقد</span></label>
            <select
              className="path-input"
              value={engineRoles.naqed}
              onChange={(e) => patchRoles({ naqed: e.currentTarget.value })}
            >
              <option value="">Default</option>
              {RESEARCH_ENGINES.map((eng) => <option key={eng} value={eng}>{engineName(eng)}</option>)}
            </select>
            <span className="field-hint">Challenges Bahes's Roadmap draft. Default: Munazir's engine.</span>
            {globalBahesNaqedSame && (
              <div className="alert">
                Naqed on the same engine as Bahes is weaker: it argues with itself in a fresh session
              </div>
            )}
          </div>
          </div>
          <div className="role-group team">
            <div className="role-group-head">
              <span className="role-group-title">Team and chat</span>
              <span className="role-group-sub">who writes, who reviews, who answers</span>
            </div>
          <div className="role-block">
              <label className="field-label role-label">Reviewers</label>
            <div className="field-row">
              {ALL_ENGINES.map((name) => (
                <label key={name} className="check">
                  <input
                    type="checkbox"
                    checked={engineRoles.reviewers.includes(name)}
                    onChange={() => patchRoles({ reviewers: toggleIn(engineRoles.reviewers, name) })}
                  />{" "}
                  {engineName(name)}
                </label>
              ))}
            </div>
            <span className="field-hint">Review the code, never the story's author while another reviewer exists. None checked: every signed-in engine.</span>
          </div>
          <div className="role-block">
              <label className="field-label role-label">Implementers</label>
            <div className="field-row">
              {ALL_ENGINES.map((name) => (
                <label key={name} className="check">
                  <input
                    type="checkbox"
                    checked={engineRoles.implementers.includes(name)}
                    onChange={() => patchRoles({ implementers: toggleIn(engineRoles.implementers, name) })}
                  />{" "}
                  {engineName(name)}
                </label>
              ))}
            </div>
            <span className="field-hint">Write, fix and repair code. None checked: every signed-in engine.</span>
          </div>
          <div className="role-block">
            <label className="field-label role-label">Mohawer <span className="role-ar">محاور</span> (chat)</label>
            <select
              className="path-input"
              value={engineRoles.mohawer}
              onChange={(e) => patchRoles({ mohawer: e.currentTarget.value })}
            >
              <option value="">Default (Claude)</option>
              {MOHAWER_ENGINES.map((eng) => <option key={eng} value={eng}>{MOHAWER_NAMES[eng]}</option>)}
            </select>
            <span className="field-hint">Answers in Chat. Reads the project; never changes it.</span>
            {engineRoles.mohawer === "codex" && <span className="field-hint">{CODEX_MOHAWER_WARNING}</span>}
          </div>
          </div>
        </>
      )}
      <div className="field-row" style={{ marginTop: 8 }}>
        <button className="primary" onClick={saveEngineRoles} disabled={!engineRoles}>
          Save engine roles
        </button>
        {rolesMsg && <span className="muted small">{rolesMsg}</span>}
      </div>

      <h2>Limits</h2>
      <p className="muted">
        Caps on every run, for all projects. Spend is never a limit.
      </p>
      <div className="form-stack">
        {limits && (
          <div className="form-grid">
            <div className="form-field">
              <label className="field-label">Run time (minutes)</label>
              <NumberInput integer min={0} value={limits.run_mins} onValue={(n) => patchLimits({ run_mins: n })} />
              <span className="field-hint">0 = no limit</span>
            </div>
            <div className="form-field">
              <label className="field-label">Time per story (minutes)</label>
              <NumberInput integer min={0} value={limits.story_mins} onValue={(n) => patchLimits({ story_mins: n })} />
              <span className="field-hint">0 = no limit</span>
            </div>
            <div className="form-field">
              <label className="field-label">Fix rounds per story</label>
              <NumberInput integer min={1} value={limits.fix_rounds} onValue={(n) => patchLimits({ fix_rounds: n })} />
            </div>
            <div className="form-field">
              <label className="field-label">Stories at once</label>
              <NumberInput integer min={1} value={limits.at_once} onValue={(n) => patchLimits({ at_once: n })} />
            </div>
          </div>
        )}
        <div className="form-actions">
          <button className="primary" onClick={saveLimits} disabled={!limits}>
            Save limits
          </button>
          {limitsMsg && <span className="muted small">{limitsMsg}</span>}
        </div>
        <div className="form-field">
          <label className="form-check">
            <input type="checkbox" checked={keepAwake} onChange={(e) => void saveKeepAwake(e.currentTarget.checked)} />
            Keep the Mac awake during a run
          </label>
          <span className="field-hint">A closed lid still puts a MacBook to sleep.</span>
          {awakeMsg && <span className="muted small">{awakeMsg}</span>}
        </div>
      </div>


      <h2>Engine sign-in</h2>
      <p className="muted">
        Checks whether each installed engine can actually run — a real, tiny probe call,
        not just whether the binary exists. Generating a brief is blocked if an assigned engine is
        unauthenticated.
      </p>
      <button className="primary" onClick={probeEngines} disabled={probing}>
        {probing ? "Probing…" : "Test engine auth"}
      </button>
      {health && (
        <>
          <div className="muted small" style={{ marginTop: 6 }}>
            Last checked: {health.checked_at}
          </div>
          <table className="tbl">
            <thead>
              <tr>
                <th>Engine</th>
                <th>Status</th>
                <th>Detail</th>
              </tr>
            </thead>
            <tbody>
              {health.probes.map((p) => (
                <tr key={p.engine}>
                  <td>{engineName(p.engine)}</td>
                  <td className={p.status === "ok" ? "ok" : "bad"}>{p.status}</td>
                  <td className="mono small" title={p.detail}>{p.detail}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}

      {scope === "global" && <AntigravityFence />}

      <DesignServers projectPaths={projectPaths} />

      <TelegramSection />

      <h2>Machine check</h2>
      <p className="muted">Verify the external tools Mezkaa orchestrates are installed.</p>
      <button className="primary" onClick={runDoctor} disabled={checking || installing !== null}>
        {checking ? "Checking…" : "Run preflight check"}
      </button>

      {tools && (
        <table className="tbl">
          <thead>
            <tr>
              <th>Tool</th>
              <th>Category</th>
              <th>Status</th>
              <th>Version</th>
              <th>Action</th>
            </tr>
          </thead>
          <tbody>
            {tools.map((t) => {
              const recipe = t.found ? t.upgrade_display : t.install_display;
              const blocked = !!t.requires_missing;
              const busy = installing !== null;
              return (
                // Fragment (not `<>`) because each row+log pair needs a key.
                <Fragment key={t.name}>
                  <tr>
                    <td>
                      {t.name}
                      {t.note && <div className="muted small">{t.note}</div>}
                    </td>
                    <td>{t.category}</td>
                    <td className={t.found ? "ok" : "bad"}>{t.found ? "found" : "missing"}</td>
                    <td className="mono small">{t.version}</td>
                    <td>
                      {installing === t.command ? (
                        <span className="field-row" style={{ alignItems: "center" }}>
                          <span className="muted small">Installing…</span>
                          <button
                            className="ghost small"
                            onClick={() => {
                              // Escape hatch for a lost terminal event: clears the
                              // frontend's belief that a run is in flight. The
                              // backend's own guard (independent of this state)
                              // still refuses a second concurrent install.
                              installingRef.current = null;
                              setInstalling(null);
                            }}
                          >
                            Reset
                          </button>
                        </span>
                      ) : !t.supported ? (
                        <span className="field-row" style={{ alignItems: "center" }}>
                          <span className="muted small">no recipe for this platform</span>
                          {t.docs_url && (
                            <a className="small" href={t.docs_url} target="_blank" rel="noreferrer">
                              How to install ↗
                            </a>
                          )}
                        </span>
                      ) : blocked ? (
                        <span className="field-row" style={{ alignItems: "center" }}>
                          <span className="muted small">
                            {t.requires_missing} is required to install {t.name}
                          </span>
                          {(() => {
                            const pl = prereqLink(t.requires_missing);
                            return pl ? (
                              <a className="small" href={pl.url} target="_blank" rel="noreferrer">
                                {pl.label} ↗
                              </a>
                            ) : null;
                          })()}
                        </span>
                      ) : recipe ? (
                        <button
                          className={t.found ? "ghost" : "primary"}
                          disabled={busy}
                          title={recipe}
                          onClick={() => setConfirm({ tool: t, upgrade: t.found })}
                        >
                          {t.found ? "Upgrade" : "Install"}
                        </button>
                      ) : t.docs_url ? (
                        <a className="small" href={t.docs_url} target="_blank" rel="noreferrer">
                          How to install ↗
                        </a>
                      ) : (
                        <span className="muted small">—</span>
                      )}
                    </td>
                  </tr>
                  {logFor === t.command && (
                    <tr>
                      <td colSpan={5}>
                        <div className="tool-log" ref={logRef}>
                          {log.length === 0 ? (
                            <div className="muted small">starting…</div>
                          ) : (
                            log.map((l, i) => (
                              <div className="tool-log-line mono small" key={i}>{l}</div>
                            ))
                          )}
                        </div>
                        {installing !== t.command && (
                          <button className="ghost small" onClick={() => setLogFor(null)}>
                            Dismiss
                          </button>
                        )}
                      </td>
                    </tr>
                  )}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      )}

      {confirm && (
        <div className="modal-backdrop" onClick={() => setConfirm(null)}>
          <div className="modal" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <strong>{confirm.upgrade ? "Upgrade" : "Install"} {confirm.tool.name}</strong>
            </div>
            <div className="modal-body">
              <p className="muted small">Mezkaa will run this command:</p>
              <div className="tool-log">
                <div className="tool-log-line mono small">
                  {confirm.upgrade ? confirm.tool.upgrade_display : confirm.tool.install_display}
                </div>
              </div>
            </div>
            <div className="modal-foot">
              <button className="ghost" onClick={() => setConfirm(null)}>Cancel</button>
              <div style={{ flex: 1 }} />
              <button
                className="primary"
                onClick={() => void startInstall(confirm.tool, confirm.upgrade)}
              >
                Run
              </button>
            </div>
          </div>
        </div>
      )}
      </>
      )}
    </section>
  );

  // Global scope renders inside App's own scroll container with its own header.
  if (scope !== "component") return body;

  // Component scope owns its chrome: a fixed header bar (title + Save) that does
  // not scroll, over a scrollable body.
  return (
    <div className="settings-component">
      <header className="settings-header">
        <h1 className="settings-title">
          <span className="gear-icon">⚙</span> {active?.name ?? "Component"} · Config
        </h1>
        {saveMsg && <span className="muted small" style={{ marginLeft: "auto" }}>{saveMsg}</span>}
        <button
          className="primary"
          style={saveMsg ? undefined : { marginLeft: "auto" }}
          onClick={save}
          disabled={saving || !draft}
        >
          {saving ? "Saving…" : "Save config"}
        </button>
      </header>
      <div className="settings-scroll">{body}</div>
    </div>
  );
}
