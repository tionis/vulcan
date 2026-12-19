// @vitest-environment happy-dom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it } from "vitest";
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
});
