// @vitest-environment happy-dom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it } from "vitest";
import { t } from "../lib/strings";
import PostBody from "./PostBody.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
});

function render(props: { html?: string; text: string; clamp?: boolean }): HTMLElement {
  mounted = mount(PostBody, { target: document.body, props });
  flushSync();
  return document.body;
}

describe("PostBody", () => {
  it("shows the server's Markdown as markup", () => {
    const body = render({ html: "<ul><li><strong>one</strong></li></ul>", text: "- **one**" });
    expect(body.querySelector(".markdown li strong")?.textContent).toBe("one");
    expect(body.textContent).not.toContain("**");
  });

  it("shows the text as text without the server's rendering", () => {
    const body = render({ text: "<b>raw</b> **x**" });
    expect(body.querySelector("b")).toBeNull();
    expect(body.querySelector("p.body")?.textContent).toBe("<b>raw</b> **x**");
  });

  it("clamps a preview", () => {
    const body = render({ html: "<p>a</p>", text: "a", clamp: true });
    expect(body.querySelector(".markdown")?.classList.contains("clamp")).toBe(true);
  });

  it("says when the clamp hides text, and keeps the hidden links out of reach", () => {
    const height = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight");
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", { configurable: true, get: () => 500 });
    try {
      const body = render({ html: "<p>long <a href='https://x.example'>x</a></p>", text: "long", clamp: true });
      const box = body.querySelector(".markdown");
      expect(box?.classList.contains("cut")).toBe(true);
      expect(box?.hasAttribute("inert")).toBe(true);
      expect(body.querySelector(".more")?.textContent).toBe(t("hub.more"));
    } finally {
      if (height) Object.defineProperty(HTMLElement.prototype, "scrollHeight", height);
      else delete (HTMLElement.prototype as { scrollHeight?: number }).scrollHeight;
    }
  });

  it("does not mark a body the clamp shows whole", () => {
    const body = render({ html: "<p>short</p>", text: "short", clamp: true });
    expect(body.querySelector(".cut")).toBeNull();
    expect(body.querySelector(".more")).toBeNull();
  });
});
