import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type { CheckSuggestion, DraftComponent, ProjectConfig, ProjectGroupSummary } from "../types";

interface Props {
  onClose: () => void;
  onCreated: (summary: ProjectGroupSummary) => void;
}

// "mobile" is every cross-platform mobile app (Flutter, React Native, …).
const PLATFORMS = ["android", "ios", "mobile", "web", "desktop", "backend"];
const RUNNERS = ["android", "ios", "mobile", "web", "desktop", "backend", "none"];
const UI_DRIVERS = ["maestro", "playwright", "none"];
const PROJECT_TYPES = ["coding", "content creating"];

function basename(p: string): string {
  const parts = p.replace(/[/\\]+$/, "").split(/[/\\]/);
  return parts[parts.length - 1] || p;
}

/** A configurable new component, or an adopted (pre-configured) one. */
interface Row {
  path: string;
  adopt: boolean;
  label: string;
  platform: string;
  runnerType: string;
  buildCmd: string;
  uiDriver: string;
  checks: string;
  checksFound: string[];
}

function rowToConfig(r: Row, projectType: string): ProjectConfig {
  const cfg: ProjectConfig = {
    schema_version: 2,
    name: r.label,
    story_source: { type: "markdown" },
    figma: { file_key: "" },
    engines: { enabled: ["claude", "codex"] },
    budgets: { max_usd: 5, max_iterations: 6, max_wall_clock_mins: 120, max_story_mins: 120, max_story_usd: 0 },
    delivery: { style: "per_story_pr" },
    orchestration: { max_parallel: 2 },
  };
  if (projectType === "coding") {
    cfg.platform = r.platform;
    cfg.runner = { type: r.runnerType, build_cmd: r.buildCmd.trim() ? r.buildCmd.trim() : null };
    cfg.ui_driver = { type: r.uiDriver };
    cfg.checks = {
      copy: [],
      init: [],
      commands: r.checks.split("\n").map((l) => l.trim()).filter((l) => l !== ""),
      timeout_mins: 20,
    };
  }
  return cfg;
}

export default function ProjectWizard({ onClose, onCreated }: Props) {
  const [step, setStep] = useState<1 | 2 | 3>(1);
  const [name, setName] = useState("");
  const [projectType, setProjectType] = useState("coding");
  const [rows, setRows] = useState<Row[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);

  async function addComponent() {
    setError(null);
    const picked = await open({ directory: true, title: "Select component folder" });
    if (typeof picked !== "string") return;
    if (rows.some((r) => r.path === picked)) {
      setError("That folder is already added.");
      return;
    }
    try {
      const probe = await invoke<{ has_config: boolean; label: string | null }>(
        "inspect_component_folder",
        { path: picked }
      );
      let checks = "";
      let checksFound: string[] = [];
      if (!probe.has_config) {
        try {
          const found = await invoke<CheckSuggestion[]>("suggest_checks", { rootPath: picked });
          checks = found.map((f) => f.command).join("\n");
          checksFound = Array.from(new Set(found.map((f) => f.found)));
        } catch {
          checks = "";
          checksFound = [];
        }
      }
      const base: Row = {
        path: picked,
        adopt: probe.has_config,
        label: probe.label || basename(picked),
        platform: "backend",
        runnerType: "backend",
        buildCmd: "",
        uiDriver: "none",
        checks,
        checksFound,
      };
      setRows((rs) => [...rs, base]);
    } catch (e) {
      setError(String(e));
    }
  }

  function updateRow(i: number, patch: Partial<Row>) {
    setRows((rs) => rs.map((r, j) => (j === i ? { ...r, ...patch } : r)));
  }
  function removeRow(i: number) {
    setRows((rs) => rs.filter((_, j) => j !== i));
  }

  async function create() {
    setCreating(true);
    setError(null);
    try {
      const components: DraftComponent[] = rows.map((r) =>
        r.adopt
          ? { path: r.path, adopt: true }
          : { path: r.path, adopt: false, config: rowToConfig(r, projectType) }
      );
      const summary = await invoke<ProjectGroupSummary>("create_project_group", {
        name,
        projectType,
        components,
      });
      onCreated(summary);
    } catch (e) {
      setError(String(e));
    } finally {
      setCreating(false);
    }
  }

  const nextDisabled = (step === 1 && !name.trim()) || (step === 2 && rows.length === 0);

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <strong>New Project</strong>
          <span className="muted small">Step {step} of 3</span>
        </div>

        {step === 1 && (
          <div className="modal-body">
            <label className="field-label">Project type</label>
            <select
              className="path-input"
              value={projectType}
              onChange={(e) => setProjectType(e.currentTarget.value)}
            >
              {PROJECT_TYPES.map((t) => (
                <option key={t} value={t}>{t}</option>
              ))}
            </select>
            <label className="field-label">Project name</label>
            <input
              className="path-input"
              autoFocus
              value={name}
              onChange={(e) => setName(e.currentTarget.value)}
            />
          </div>
        )}

        {step === 2 && (
          <div className="modal-body">
            <div className="field-row">
              <button className="primary" onClick={addComponent}>
                + Add component…
              </button>
            </div>
            {rows.length === 0 && <div className="stub">No components yet.</div>}
            {rows.map((r, i) => (
              <div key={r.path} className="detail-block">
                <div className="project-main">
                  <strong>{r.label || "(component)"}</strong>
                  <span className="mono small">{r.path}</span>
                  <button className="ghost" onClick={() => removeRow(i)}>
                    Remove
                  </button>
                </div>
                {r.adopt ? (
                  <span className="ok small">adopts existing .mezkaa/config.toml</span>
                ) : (
                  <div className="wizard-fields">
                    <label className="field-label">Label</label>
                    <input
                      className="path-input"
                      value={r.label}
                      onChange={(e) => updateRow(i, { label: e.currentTarget.value })}
                    />
                    {projectType === "coding" && (
                      <>
                        <label className="field-label">Platform</label>
                        <select
                          className="path-input"
                          value={r.platform}
                          onChange={(e) => updateRow(i, { platform: e.currentTarget.value })}
                        >
                          {PLATFORMS.map((p) => (
                            <option key={p} value={p}>{p}</option>
                          ))}
                        </select>
                        <label className="field-label">Runner</label>
                        <select
                          className="path-input"
                          value={r.runnerType}
                          onChange={(e) => updateRow(i, { runnerType: e.currentTarget.value })}
                        >
                          {RUNNERS.map((p) => (
                            <option key={p} value={p}>{p}</option>
                          ))}
                        </select>
                        <label className="field-label">Build command</label>
                        <input
                          className="path-input mono"
                          value={r.buildCmd}
                          onChange={(e) => updateRow(i, { buildCmd: e.currentTarget.value })}
                        />
                        <label className="field-label">UI driver</label>
                        <select
                          className="path-input"
                          value={r.uiDriver}
                          onChange={(e) => updateRow(i, { uiDriver: e.currentTarget.value })}
                        >
                          {UI_DRIVERS.map((p) => (
                            <option key={p} value={p}>{p}</option>
                          ))}
                        </select>
                        <label className="field-label">Check commands (one per line)</label>
                        <textarea
                          className="path-input mono"
                          rows={3}
                          value={r.checks}
                          onChange={(e) => updateRow(i, { checks: e.currentTarget.value })}
                        />
                        <span className="field-hint">
                          {r.checksFound.length > 0
                            ? `Found: ${r.checksFound.join(", ")}. Mezkaa runs these after each story; a story is done only when they pass.`
                            : "Mezkaa runs these after each story; a story is done only when they pass. You can fill them in later on the component's Config screen."}
                        </span>
                      </>
                    )}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}

        {step === 3 && (
          <div className="modal-body">
            <p className="muted">
              Create <strong>{name}</strong> ({projectType}) with {rows.length} component
              {rows.length === 1 ? "" : "s"}:
            </p>
            <ul className="project-list">
              {rows.map((r) => (
                <li key={r.path} className="project-row">
                  <div className="project-main">
                    <strong>{r.label}</strong>
                    <span className="mono small">{r.path}</span>
                  </div>
                  <span className="muted small">{r.adopt ? "adopt" : "new"}</span>
                </li>
              ))}
            </ul>
          </div>
        )}

        {error && <div className="alert">{error}</div>}

        <div className="modal-foot">
          <button className="ghost" onClick={onClose}>
            Cancel
          </button>
          <div style={{ flex: 1 }} />
          {step > 1 && (
            <button className="ghost" onClick={() => setStep((s) => (s - 1) as 1 | 2 | 3)}>
              Back
            </button>
          )}
          {step < 3 && (
            <button
              className="primary"
              disabled={nextDisabled}
              onClick={() => setStep((s) => (s + 1) as 1 | 2 | 3)}
            >
              Next
            </button>
          )}
          {step === 3 && (
            <button className="primary" disabled={creating} onClick={create}>
              {creating ? "Creating…" : "Create"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
