import { createElement, isValidElement, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const openUrl = vi.fn((_url: string) => Promise.resolve());
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: (url: string) => openUrl(url) }));

import { RivalLink } from "./FeatureDetail";

describe("RivalLink", () => {
  beforeEach(() => openUrl.mockClear());

  it("is a button with no href that opens an http(s) link", () => {
    const html = renderToStaticMarkup(createElement(RivalLink, { url: "https://daisydiskapp.com", children: "DaisyDisk" }));
    expect(html).toBe('<button type="button" class="rm-web-link">DaisyDisk</button>');
    expect(html).not.toContain("href");
    const el = RivalLink({ url: "https://daisydiskapp.com", children: "DaisyDisk" }) as ReactElement<{ onClick(): void }>;
    el.props.onClick();
    expect(openUrl).toHaveBeenCalledWith("https://daisydiskapp.com");
  });

  it("shows a link that is not http(s) as plain text", () => {
    for (const url of ["javascript:alert(1)", "file:///etc/hosts", "/relative", ""]) {
      const html = renderToStaticMarkup(createElement(RivalLink, { url, children: "DaisyDisk" }));
      expect(html).toBe("DaisyDisk");
      const el = RivalLink({ url, children: "DaisyDisk" });
      expect(isValidElement(el) && el.type === "button").toBe(false);
    }
    expect(openUrl).not.toHaveBeenCalled();
  });
});
