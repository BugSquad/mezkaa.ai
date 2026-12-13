import type { JudgeEvent, TimelineEvent } from "../types";
import { clockTime, parkHead } from "./runScreen";

// "budget" appears only in older timelines: a cost limit no longer used.
export function limitName(reason?: string | null): string {
  return reason === "budget" ? "cost limit (no longer used)" : reason === "wall_clock" ? "time limit" : (reason ?? "limit");
}

/** `ℹ plugins: a, b` becomes a count; the names go to the hover title. */
export function pluginsLine(text: string): { text: string; title: string } | null {
  const m = text.match(/^ℹ plugins: (.+)$/);
  if (!m) return null;
  const names = m[1].split(",").map((n) => n.trim()).filter((n) => n !== "");
  if (names.length === 0) return null;
  return { text: `ℹ ${names.length} Claude plugin${names.length === 1 ? "" : "s"}`, title: names.join(", ") };
}

// Renders one judge-progress event into a decision-log line (the Agents tab's
// Main Terminal and the Events tab).
export function renderJudgeLine(p: JudgeEvent): string | null {
  switch (p.kind) {
    case "started": return `▶ autopilot started — ${p.queued ?? 0} stories queued`;
    case "dispatch": return `dispatch ${p.story} → ${p.engine}`;
    case "review": return `${p.story} → review by ${p.engine}`;
    case "verdict": return `${p.story} verdict: ${p.verdict?.toUpperCase()}`;
    case "fix": return `${p.story} → fix ${p.iter}`;
    case "finalize": return `${p.story} → In Review${p.reason ? ` (${p.reason})` : ""}`;
    case "limit_reached": return `■ ${limitName(p.reason)} reached — starting nothing new; stopping once ${p.running ?? 0} running agent(s) finish`;
    case "halt": return p.reason === "drained"
      ? "■ autopilot finished — nothing left to run"
      : p.reason === "stopped"
      ? "■ Stopped by you. Unfinished stories are back in the queue; press ▶ to continue."
      : p.reason === "machine_not_ready"
      ? "■ Stopped: a component can't run its checks on this machine. Fix it (see the ⏸ line above), then press ▶."
      : p.reason === "budget"
      ? "■ Stopped: cost limit (no longer used)"
      : `■ Stopped: ${limitName(p.reason)} reached. Work so far is kept; raise the run time under Limits in Settings, then press ▶ to continue.`;
    case "stopped": return `■ autopilot stopped`;
    case "needs_decision": return `${p.story} → ❓ needs a decision${p.question ? `: ${p.question}` : ""}`;
    case "decision": return `${p.story} → decided (${p.verdict})${p.answer ? `: ${p.answer}` : ""}${p.reason === "flagged" ? " ⚠ flagged for review" : ""}`;
    case "consult": return `${p.story} → asking the Orchestrator (${p.engine}): ${p.reason ?? "blocked"}`;
    case "parked": return `${p.story} → ⏸ parked: ${parkHead(p.reason ?? "needs human")}`;
    case "checks": return `${p.story} ✗ checks failed${p.reason ? `: ${p.reason}` : ""}`;
    case "checks_passed": return `${p.story} ✓ checks passed${p.reason ? `: ${p.reason}` : ""}`;
    case "pr_opened": return p.verdict === "updated"
      ? `⎇ PR for ${p.feature} (${p.reason}) updated: ${p.url}`
      : `⎇ PR for ${p.feature} (${p.reason}): ${p.url}`;
    case "pr_skipped": return `⎇ PR for ${p.feature} skipped: ${p.reason}`;
    case "pr_failed": return `⎇ PR for ${p.feature} FAILED: ${p.reason}`;
    case "preflight": return p.reason != null ? (pluginsLine(p.reason)?.text ?? p.reason) : null;
    case "outcome": return `${p.story} ✗ ${p.role ?? "run"} by ${p.engine}: ${p.reason}`;
    case "recovery": return `${p.story} ↻ ${p.reason}`;
    case "waiting": return `${p.story} ⏳ ${p.reason}`;
    case "engine_paused": return `⏸ ${p.engine} paused: ${p.reason}`;
    case "engine_resumed": return `▶ ${p.engine} can take work again`;
    case "engine_paced": {
      const until = p.until != null ? ` until ${clockTime(p.until, Date.now())}` : "";
      const used = p.reason ? `${p.reason} of its usage limit is used.` : "its usage limit is nearly used.";
      return p.verdict === "stopped"
        ? `⏸ ${p.engine}: ${used} Nothing new starts on it${until}.`
        : p.verdict === "slowed"
        ? `◔ ${p.engine}: ${used} One story at a time on it${until}.`
        : p.verdict === "normal"
        ? `▶ ${p.engine}: its usage limit no longer holds it back.`
        : null;
    }
    case "red_base": return p.reason ?? null;
    case "machine_paused": return `⏸ ${p.component}: checks can't run on this machine — ${p.reason}`;
    case "flaky": return `${p.story} ~ flaky test passed on re-run: ${p.reason}`;
    case "scope": return `${p.story} → out-of-scope change ${p.verdict === "keep" ? "kept" : "to be removed"} (Judge): ${p.reason}`;
    case "plan": {
      const [first, ...rest] = (p.reason ?? "").split("\n").filter((l) => l.trim() !== "");
      return [`▸ plan: ${first ?? ""}`, ...rest.map((l) => `    ${l}`)].join("\n");
    }
    case "plan_rejected": return `⚠ plan rejected, running on rules: ${p.reason}`;
    case "ready_for_test": return `✓ ${p.story} ready for test`;
    case "run_summary": return `▣ run summary: ${p.reason ?? p.path}`;
    case "incident": return `${p.story ?? (p.feature ? `PR for ${p.feature}` : "run")} ⚠ incident: ${p.reason ?? p.path}`;
    default: return null;
  }
}

/** A timeline event's `detail` as an object: a line read back from a project
 *  folder is untrusted, so a `null` or non-object detail reads as `{}`. */
export function detailOf(e: TimelineEvent): Record<string, unknown> {
  const d: unknown = e.detail;
  return d !== null && typeof d === "object" && !Array.isArray(d) ? (d as Record<string, unknown>) : {};
}

const feedbackLine = (name: string, d: Record<string, unknown>): string =>
  [name, d.feature, d.round != null ? `round ${d.round}` : null].filter((x) => x != null && x !== "").join(" \u00b7 ");

// Renders one persisted timeline event: Judge events as the live log shows
// them, plus the session end and the runs' own done/error events.
export function renderTimelineLine(e: TimelineEvent): string | null {
  const d = detailOf(e) as Record<string, string | undefined>;
  switch (e.kind) {
    case "session_end": return `■ session ended (${d.reason ?? "stopped"})`;
    case "agent_error": return `${e.story} ⚠ run error: ${d.error ?? "unknown"}`;
    case "agent_done": return `${e.story} run finished (${e.engine})`;
    case "comments_found": return feedbackLine("New PR comments", d);
    case "feedback_sent": return feedbackLine("Feedback sent", d);
    case "feedback_posted": return feedbackLine("Feedback summary posted", d);
    case "feedback_dropped": return feedbackLine("Feedback round dropped", d);
    default:
      return e.kind.startsWith("agent_") ? null : renderJudgeLine({ story: e.story ?? undefined, ...(d as object), kind: e.kind } as JudgeEvent);
  }
}
