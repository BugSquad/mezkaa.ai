import type { ProjectConfig, ProjectGroupDetail } from "../../types";
import type { SettingsPart } from "./nav";
import { buttonText, type BriefRun } from "./briefProgress";
import Settings from "../../views/Settings";
import ComponentConfig from "../../views/ComponentConfig";
import Integrations from "../../views/Integrations";
import AboutSection, { type AboutUpdate } from "../../views/AboutSection";

interface SettingsScreenProps {
  part: SettingsPart;
  projectAvailable: boolean;
  onPart: (p: SettingsPart) => void;
  project: ProjectGroupDetail | null;
  /** The selected tab's project name, for its segment; null on All. */
  projectName: string | null;
  configTarget: { path: string; config: ProjectConfig | null } | null;
  onOpenConfig: (path: string) => void;
  onCloseConfig: () => void;
  onConfigSaved: () => void;
  onGenerateBrief: (path: string) => void;
  briefBlocked: string | null;
  /** The brief being generated now, or null. */
  briefRun: BriefRun | null;
  onRemoveProject: () => void;
  removeBlocked: string | null;
  update: AboutUpdate;
}

function lastSegment(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

export default function SettingsScreen(p: SettingsScreenProps) {
  const components = p.project?.components ?? [];
  const projectName = p.projectName ?? p.project?.summary.name ?? "Project";
  return (
    <div className="settings-screen-root">
      <div className="settings-screen-switch" role="group" aria-label="Settings scope">
        {/* General first, and the default; the second segment carries the
            selected project's own name. */}
        <button
          className={`settings-screen-seg ${p.part === "mezkaa" ? "active" : ""}`}
          title="Settings that apply to every project"
          onClick={() => p.onPart("mezkaa")}
        >
          General
        </button>
        <button
          className={`settings-screen-seg ${p.part === "project" ? "active" : ""}`}
          disabled={!p.projectAvailable}
          title={p.projectAvailable ? `Settings of ${projectName}` : "Pick a project tab"}
          onClick={() => p.onPart("project")}
        >
          {projectName}
        </button>
      </div>
      <div className="settings-screen-body">
        {p.part === "mezkaa" ? (
          <div className="settings-scroll">
            <h1 className="settings-title"><span className="gear-icon">⚙</span> Settings</h1>
            <Settings
              active={null}
              config={null}
              onSaved={() => {}}
              projectPaths={p.projectAvailable ? components.map((c) => c.path) : []}
            />
            <h2 className="settings-screen-heading">Integrations</h2>
            <Integrations />
            <AboutSection update={p.update} />
          </div>
        ) : p.configTarget ? (
          // Not a scroll box: the config keeps its own fixed header (with Save)
          // over its own scrolling body.
          <div className="settings-screen-config">
            <button className="ghost settings-screen-back" title={`Back to ${projectName}'s components`} onClick={p.onCloseConfig}>
              ← {projectName}
            </button>
            <ComponentConfig
              path={p.configTarget.path}
              name={components.find((c) => c.path === p.configTarget!.path)?.label ?? p.configTarget.path}
              config={p.configTarget.config}
              projectPaths={components.length ? components.map((c) => c.path) : [p.configTarget.path]}
              onSaved={p.onConfigSaved}
            />
          </div>
        ) : (
          <div className="settings-scroll">
            {components.map((c) => (
              <div key={c.path} className="settings-screen-row">
                <div className="settings-screen-row-main">
                  <div className="settings-screen-row-title">{c.label ?? lastSegment(c.path)}</div>
                  <div className="settings-screen-row-path">{c.path}</div>
                  <div className="settings-screen-marks">
                    <span className={c.has_config ? "on" : "off"}>{c.has_config ? "config ✓" : "no config"}</span>
                    <span className={c.has_brief ? "on" : "off"}>{c.has_brief ? "brief ✓" : "no brief"}</span>
                  </div>
                </div>
                <button
                  className="ghost"
                  disabled={p.briefBlocked != null}
                  title={p.briefBlocked ?? (c.has_brief ? "Regenerate this component's brief" : "Generate this component's brief")}
                  onClick={() => p.onGenerateBrief(c.path)}
                >
                  {p.briefRun && p.briefRun.path === c.path ? buttonText(p.briefRun) : c.has_brief ? "Regenerate brief" : "Generate brief"}
                </button>
                <button className="ghost" title="Open this component's config" onClick={() => p.onOpenConfig(c.path)}>
                  Open config
                </button>
              </div>
            ))}
            <button
              className="settings-screen-remove"
              disabled={p.removeBlocked != null}
              title={p.removeBlocked ?? "Remove this project from Mezkaa"}
              onClick={p.onRemoveProject}
            >
              Remove project…
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
