// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import PairView from "./PairView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

interface Call {
  route: string;
  body: Record<string, unknown>;
}

/** Answers `hub/api/pair/<action>` with `answers`, recording the calls. */
function stubPair(answers: Record<string, [number, unknown]>): Call[] {
  const calls: Call[] = [];
  vi.stubGlobal("fetch", async (input: URL | string, init?: RequestInit) => {
    const route = new URL(String(input)).pathname.replace(/^.*\/hub\/api\//, "");
    calls.push({ route, body: JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown> });
    const [status, answer] = answers[route] ?? [404, { error: { code: "not_found", message: "no such request" } }];
    return new Response(JSON.stringify(answer), { status });
  });
  return calls;
}

async function settled(): Promise<void> {
  for (let round = 0; round < 10; round++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  flushSync();
}

function type(value: string): void {
  const input = document.querySelector<HTMLInputElement>("input[name=code]")!;
  input.value = value;
  input.dispatchEvent(new Event("input", { bubbles: true }));
  flushSync();
}

function submit(): void {
  document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
}

const claimed = {
  request: {
    name: "sprite-a",
    profile: "agent",
    vault: "notes",
    expiry: "90d",
    host_label: "Eric's <b>laptop</b>",
    source: "198.51.100.7",
    behind_proxy: false,
    requested_at: Math.floor(Date.now() / 1000),
    expires_at: Math.floor(Date.now() / 1000) + 600,
    sponsor: null,
  },
  profiles: ["agent", "reader"],
  expiries: ["1d", "30d", "90d"],
};

describe("PairView", () => {
  it("shows a claimed request apart from what the requester says, and approves it narrower", async () => {
    const calls = stubPair({
      "pair/claim": [200, claimed],
      "pair/approve": [200, { approved: true, profile: "reader", expiry: "30d" }],
    });
    mounted = mount(PairView, { target: document.body });
    type("wdjb mjht");
    submit();
    await settled();
    expect(calls[0]).toEqual({ route: "pair/claim", body: { code: "WDJB-MJHT" } });
    expect(document.querySelector(".name")?.textContent).toBe("sprite-a");
    expect(document.querySelector(".source")?.textContent).toBe("198.51.100.7");
    // The self-declared label is text in its own box, never markup.
    const declared = document.querySelector(".declared")!;
    expect(declared.querySelector(".host")?.textContent).toBe("Eric's <b>laptop</b>");
    expect(declared.querySelector("b")).toBeNull();
    expect(document.body.textContent).toContain("Not sponsored");

    const select = (name: string, value: string): void => {
      const element = document.querySelector<HTMLSelectElement>(`select[name=${name}]`)!;
      element.value = value;
      element.dispatchEvent(new Event("change", { bubbles: true }));
      flushSync();
    };
    select("profile", "reader");
    select("expiry", "30d");
    document.querySelector<HTMLButtonElement>("button.approve")!.click();
    await settled();
    expect(calls[1]).toEqual({
      route: "pair/approve",
      body: { code: "WDJB-MJHT", profile: "reader", expiry: "30d" },
    });
    expect(document.querySelector("[role=status]")?.textContent).toContain("Approved sprite-a with profile reader for 30 days");
  });

  it("rejects a request", async () => {
    const calls = stubPair({ "pair/claim": [200, claimed], "pair/reject": [200, { rejected: true }] });
    mounted = mount(PairView, { target: document.body });
    type("WDJB-MJHT");
    submit();
    await settled();
    document.querySelector<HTMLButtonElement>("button.reject")!.click();
    await settled();
    expect(calls.map((call) => call.route)).toEqual(["pair/claim", "pair/reject"]);
    expect(document.querySelector("[role=status]")?.textContent).toContain("Rejected sprite-a");
  });

  it("says no such request, and that the form is locked", async () => {
    stubPair({});
    mounted = mount(PairView, { target: document.body });
    type("AAAA-AAAA");
    submit();
    await settled();
    expect(document.querySelector("[role=alert]")?.textContent).toContain("No such request");
    unmount(mounted);
    stubPair({ "pair/claim": [429, { error: { code: "locked", message: "locked" } }] });
    mounted = mount(PairView, { target: document.body });
    type("AAAA-AAAA");
    submit();
    await settled();
    expect(document.querySelector("[role=alert]")?.textContent).toContain("locked");
  });

  it("waits for a whole code", () => {
    stubPair({});
    mounted = mount(PairView, { target: document.body });
    type("WDJB-MJ");
    expect(document.querySelector<HTMLButtonElement>("button[type=submit]")!.disabled).toBe(true);
  });

  it("closes the card when the request is gone, and asks to sign in on a 401", async () => {
    const calls = stubPair({
      "pair/claim": [200, { ...claimed, request: { ...claimed.request, source: null, behind_proxy: true } }],
    });
    mounted = mount(PairView, { target: document.body });
    type("WDJB-MJHT");
    submit();
    await settled();
    expect(document.querySelector(".source")?.textContent?.trim()).toBe("behind a proxy, unknown");
    expect(document.querySelector(".expires")?.textContent).not.toBe("");
    // Approving a request gone meanwhile closes the card instead of
    // inviting more clicks.
    document.querySelector<HTMLButtonElement>("button.approve")!.click();
    await settled();
    expect(calls.map((call) => call.route)).toEqual(["pair/claim", "pair/approve"]);
    expect(document.querySelector("button.approve")).toBeNull();
    expect(document.querySelector("[role=alert]")?.textContent).toContain("expired");

    unmount(mounted);
    stubPair({ "pair/claim": [401, { error: { code: "unauthenticated", message: "sign in" } }] });
    mounted = mount(PairView, { target: document.body });
    type("WDJB-MJHT");
    submit();
    await settled();
    expect(document.querySelector("[role=alert] a")?.getAttribute("href")).toContain("hub/login");
  });

  it("closes the card at the request's expiry", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const soon = { ...claimed, request: { ...claimed.request, expires_at: Math.floor(Date.now() / 1000) + 5 } };
      stubPair({ "pair/claim": [200, soon] });
      mounted = mount(PairView, { target: document.body });
      type("WDJB-MJHT");
      submit();
      for (let round = 0; round < 10; round++) {
        await vi.advanceTimersByTimeAsync(0);
        await tick();
      }
      expect(document.querySelector("button.approve")).not.toBeNull();
      await vi.advanceTimersByTimeAsync(6_000);
      flushSync();
      expect(document.querySelector("button.approve")).toBeNull();
      expect(document.querySelector("[role=alert]")?.textContent).toContain("expired");
    } finally {
      vi.useRealTimers();
    }
  });
});
