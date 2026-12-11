import { describe, it, expect } from "vitest";
import { accepts, canOpen, pairedLine, panelOf, waitingLine } from "./telegram";
import type { TgView } from "./telegram";

function view(over: Partial<TgView>): TgView {
  return {
    state: "none",
    bot: null,
    link: null,
    expires_at: null,
    paired_name: null,
    paired_username: null,
    alerts: false,
    trouble: null,
    dev: false,
    ...over,
  };
}

describe("panelOf", () => {
  it("picks the panel for each state", () => {
    expect(panelOf(view({ state: "none" }), 100)).toBe("connect");
    expect(panelOf(view({ state: "paired" }), 100)).toBe("paired");
    expect(panelOf(view({ state: "waiting", expires_at: 200 }), 100)).toBe("link");
    expect(panelOf(view({ state: "waiting", expires_at: 100 }), 100)).toBe("expired");
    expect(panelOf(view({ state: "connected" }), 100)).toBe("expired");
  });
});

describe("pairedLine", () => {
  it("names the person, the username and the bot", () => {
    const base = { state: "paired" as const, bot: "mz_bot" };
    expect(pairedLine(view({ ...base, paired_name: "Sam", paired_username: "sam" }))).toBe("Paired with Sam (@sam) through @mz_bot");
    expect(pairedLine(view({ ...base, paired_name: "Sam" }))).toBe("Paired with Sam through @mz_bot");
    expect(pairedLine(view(base))).toBe("Paired through @mz_bot");
  });
});

describe("waitingLine", () => {
  it("rounds the minutes up and uses the singular", () => {
    const v = view({ state: "waiting", expires_at: 1000 });
    expect(waitingLine(v, 400)).toBe("Waiting for Start… the link works for 10 more minutes.");
    expect(waitingLine(v, 939)).toBe("Waiting for Start… the link works for 2 more minutes.");
    expect(waitingLine(v, 940)).toBe("Waiting for Start… the link works for 1 more minute.");
    expect(waitingLine(v, 999)).toBe("Waiting for Start… the link works for 1 more minute.");
  });
});

describe("canOpen", () => {
  it("allows only an https t.me link", () => {
    expect(canOpen("https://t.me/bot?start=abc")).toBe(true);
    expect(canOpen("http://t.me/bot?start=abc")).toBe(false);
    expect(canOpen("https://example.com/bot")).toBe(false);
    expect(canOpen(null)).toBe(false);
  });
});

describe("accepts", () => {
  it("a read that started before a newer event is dropped", () => {
    // read #1 started, then event #2 was applied
    expect(accepts(2, 1)).toBe(false);
  });
  it("the newest read is applied", () => {
    expect(accepts(0, 1)).toBe(true);
    expect(accepts(1, 2)).toBe(true);
  });
  it("two reads that finish out of order leave the newer one's view", () => {
    let applied = 0;
    const finish = (started: number) => {
      if (accepts(applied, started)) { applied = started; return true; }
      return false;
    };
    expect(finish(2)).toBe(true);
    expect(finish(1)).toBe(false);
    expect(applied).toBe(2);
  });
});
