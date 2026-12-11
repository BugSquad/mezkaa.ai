import Settings from "./Settings";
import type { ProjectConfig } from "../types";

interface Props {
  path: string;
  name: string;
  config: ProjectConfig | null;
  onSaved: () => void;
  projectPaths: string[];
}

// The per-component config, shown in the main content area (not a dialog).
// Settings (component scope) owns the chrome — a fixed header bar with the
// title + Save, over a scrollable body — so this is a thin adapter.
export default function ComponentConfig(p: Props) {
  return (
    <Settings
      active={{ name: p.name, root_path: p.path }}
      config={p.config}
      scope="component"
      projectPaths={p.projectPaths}
      onSaved={() => p.onSaved()}
    />
  );
}
