// @vitest-environment happy-dom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it } from "vitest";
import type { Ask } from "../lib/hub";
import AskCard from "./AskCard.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
});

const ask: Ask = {
  id: "01ASK",
  thread: "01THREAD",
  thread_title: "Deploy",
  position: 4,
  state_position: 4,
  asker: { display: "builder", grant: "builder" },
  to: "@owner",
  type: "decision",
  title: "Which branch?",
  body: "Pick one:\n\n- **main**\n- `next`",
  body_html: "<p>Pick one:</p>\n<ul><li><strong>main</strong></li><li><code>next</code></li></ul>",
  buttons: ["main", "next"],
  text: false,
  deadline: "2026-12-20T10:00:00Z",
  urgency: "normal",
  state: "pending",
  settled: false,
  created_at: "2026-12-19T10:00:00Z",
  answerable: true,
};

describe("AskCard", () => {
  it("renders the body's Markdown as the thread page does", () => {
    mounted = mount(AskCard, { target: document.body, props: { ask, vaultId: "v" } });
    flushSync();
    // Set apart as the asker's words, not as the card's own blocks.
    const body = document.body.querySelector(".ask blockquote.said .markdown");
    expect(body?.querySelector("li strong")?.textContent).toBe("main");
    expect(body?.querySelector("code")?.textContent).toBe("next");
    expect(document.body.textContent).not.toContain("**main**");
  });

  it("shows the body as text when the server sent no HTML", () => {
    const { body_html: _, ...plain } = ask;
    mounted = mount(AskCard, { target: document.body, props: { ask: plain, vaultId: "v", readOnly: true } });
    flushSync();
    expect(document.body.querySelector(".ask .markdown")).toBeNull();
    expect(document.body.querySelector(".ask p.body")?.textContent).toContain("**main**");
  });

  it("says project, type and who to whom, never direct", () => {
    const shown: Ask = {
      ...ask,
      thread_project: "infra",
      thread_type: "incident",
      audience: "eric",
      starter: { display: "ops-agent", grant: "ops-agent" },
    };
    mounted = mount(AskCard, { target: document.body, props: { ask: shown, vaultId: "v", reader: "eric" } });
    flushSync();
    expect(document.body.querySelector(".ask .where")?.textContent).toBe("infra · Incident · ops-agent → you");
    expect(document.body.textContent).not.toContain("direct");
  });
});
