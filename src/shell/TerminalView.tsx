import { useState } from "react";
import TranscriptTerminal from "./TranscriptTerminal";
import TerminalCell from "./TerminalCell";

export interface Agent {
  id: number;
  engine: string;
  title: string;
  status: "idle" | "running" | "done" | "error";
  runId?: string;
  storyId?: string;
  storyPath?: string;
  branch?: string;
  filesChanged?: number;
  /** The engine finished and Mezkaa's build/test checks are running. */
  checking?: boolean;
}

interface Props {
  agents: Agent[];
  onCloseAgent: (id: number) => void;
  briefLog: string[];
  agentLogs: Record<string, string[]>;
}

function cellStatus(a: Agent): string | undefined {
  switch (a.status) {
    case "running": return a.checking ? "checking…" : "running…";
    case "done": return `done · ${a.filesChanged ?? 0} files · ${a.branch ?? ""}`.trim();
    case "error": return "error";
    default: return undefined;
  }
}

export default function TerminalView({ agents, onCloseAgent, briefLog, agentLogs }: Props) {
  const [expanded, setExpanded] = useState<"main" | number | null>(null);

  return (
    // Not positioned: an expanded cell anchors to the (non-scrolling) host in
    // App, so it covers the visible area even when the grid is scrolled.
    <div className="term-grid">
      <TerminalCell
        title="Main Terminal"
        closable={false}
        expanded={expanded === "main"}
        onToggleExpand={() => setExpanded(expanded === "main" ? null : "main")}
      >
        <TranscriptTerminal lines={briefLog} />
      </TerminalCell>

      {agents.map((a) => (
        <TerminalCell
          key={a.id}
          title={a.title}
          engine={a.engine}
          status={cellStatus(a)}
          closable
          expanded={expanded === a.id}
          onClose={() => onCloseAgent(a.id)}
          onToggleExpand={() => setExpanded(expanded === a.id ? null : a.id)}
        >
          {a.runId ? (
            <TranscriptTerminal lines={agentLogs[a.runId] ?? []} />
          ) : (
            <div className="term-placeholder">idle — run a story from the board to start work</div>
          )}
        </TerminalCell>
      ))}
    </div>
  );
}
