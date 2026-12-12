import { describe, expect, it } from "vitest";
import {
  NO_UPDATE,
  WAITS,
  installErrorText,
  onBlockedChange,
  onInstallResult,
  onInstallStart,
  onReady,
  readyTitle,
  restartBlocked,
  restartButton,
  type UpdateState,
} from "./update";
import type { BusyJob } from "../types";

const job: BusyJob = { id: 1, kind: "k", text: "Working", progress: null };

describe("update", () => {
  it("readyTitle names the version", () => {
    expect(readyTitle({ version: "0.2.0", notes: "" })).toBe("Mezkaa 0.2.0 is ready");
  });

  it("restartBlocked is null when idle", () => {
    expect(restartBlocked([], null)).toBeNull();
    expect(restartBlocked([], "stopped")).toBeNull();
  });

  it("restartBlocked waits for a busy job", () => {
    expect(restartBlocked([job], "stopped")).toBe("Waits for the current work to finish");
  });

  it.each(["preparing", "running", "halting"])("restartBlocked waits in mode %s", (m) => {
    expect(restartBlocked([], m)).toBe("Waits for the current work to finish");
  });

  it("install_error_is_shown_and_ready_kept", () => {
    const s: UpdateState = { ready: { version: "0.2.0", notes: "n" }, error: null, installing: false };
    const next = onInstallResult(s, { ok: false, error: "boom" });
    expect(next.ready).toEqual(s.ready);
    expect(next.error).toBe("boom");
  });

  it("a successful install clears the error", () => {
    const s: UpdateState = { ready: { version: "0.2.0", notes: "" }, error: "x", installing: false };
    expect(onInstallResult(s, { ok: true }).error).toBeNull();
  });

  const ready = { version: "0.2.0", notes: "n" };

  it("installing disables the button and reads Restarting…", () => {
    const s = onInstallStart({ ready, error: "old", installing: false });
    expect(s).toEqual({ ready, error: null, installing: true });
    expect(restartButton(s, null)).toEqual({ disabled: true, label: "Restarting…" });
    expect(restartButton(s, WAITS)).toEqual({ disabled: true, label: "Restarting…" });
  });

  it("the button follows the work when not installing", () => {
    const s: UpdateState = { ready, error: null, installing: false };
    expect(restartButton(s, null)).toEqual({ disabled: false, label: "Restart to update" });
    expect(restartButton(s, WAITS)).toEqual({ disabled: true, label: "Restart to update" });
  });

  it("a failure ends installing, keeps the ready update and sets the error", () => {
    const s = onInstallStart({ ready, error: null, installing: false });
    const next = onInstallResult(s, { ok: false, error: "Waits for the current work to finish" });
    expect(next).toEqual({ ready, error: "Waits for the current work to finish", installing: false });
    expect(restartButton(next, null)).toEqual({ disabled: false, label: "Restart to update" });
  });

  it("a success stays installing: the app is restarting", () => {
    const s = onInstallStart({ ready, error: null, installing: false });
    expect(onInstallResult(s, { ok: true }).installing).toBe(true);
  });

  it("a shown error clears when the work ends", () => {
    const s: UpdateState = { ready, error: "Waits for the current work to finish", installing: false };
    expect(onBlockedChange(s, WAITS, null).error).toBeNull();
    expect(onBlockedChange(s, WAITS, WAITS)).toBe(s);
    expect(onBlockedChange(s, null, WAITS)).toBe(s);
    expect(onBlockedChange(s, null, null)).toBe(s);
  });

  it("onReady keeps the error and install state", () => {
    expect(NO_UPDATE).toEqual({ ready: null, error: null, installing: false });
    expect(onReady(NO_UPDATE, ready)).toEqual({ ready, error: null, installing: false });
  });

  it("installErrorText keeps strings as they stand", () => {
    expect(installErrorText("Mezkaa is restarting to update.")).toBe("Mezkaa is restarting to update.");
    expect(installErrorText(new Error("bad"))).toBe("bad");
    expect(installErrorText(42)).toBe("42");
  });
});
