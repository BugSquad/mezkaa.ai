// What the Settings → Telegram section shows, decided from the view the Rust side sends.

export interface TgView {
  state: "none" | "connected" | "waiting" | "paired";
  bot: string | null;
  link: string | null;
  /** Unix seconds. */
  expires_at: number | null;
  paired_name: string | null;
  paired_username: string | null;
  alerts: boolean;
  trouble: string | null;
  dev: boolean;
}

export type Panel = "connect" | "link" | "expired" | "paired";

export function panelOf(v: TgView, nowSecs: number): Panel {
  if (v.state === "none") return "connect";
  if (v.state === "paired") return "paired";
  if (v.state === "waiting" && v.expires_at !== null && v.expires_at > nowSecs) return "link";
  return "expired";
}

export function pairedLine(v: TgView): string {
  const bot = `@${v.bot ?? ""}`;
  if (!v.paired_name) return `Paired through ${bot}`;
  const who = v.paired_username ? `${v.paired_name} (@${v.paired_username})` : v.paired_name;
  return `Paired with ${who} through ${bot}`;
}

export function waitingLine(v: TgView, nowSecs: number): string {
  const left = Math.max(0, (v.expires_at ?? nowSecs) - nowSecs);
  const n = Math.max(1, Math.ceil(left / 60));
  return `Waiting for Start… the link works for ${n} more ${n === 1 ? "minute" : "minutes"}.`;
}

export function canOpen(link: string | null): boolean {
  return link !== null && link.startsWith("https://t.me/");
}

/** Every read of the state and every `telegram-state` event takes a rising number. A read's answer is
 *  shown only if nothing numbered later has been applied since the read started. */
export function accepts(lastApplied: number, started: number): boolean {
  return started > lastApplied;
}
