import { afterEach, describe, expect, it, vi } from "vitest";
import { apiUrl, rememberFragment, restoreFragment, signInHref } from "./api";

describe("apiUrl", () => {
  it("addresses routes below the app's base with encoded parameters", () => {
    const base = new URL("https://mcp.example/mcp/app/");
    expect(apiUrl(base, "me").href).toBe("https://mcp.example/mcp/app/api/me");
    expect(apiUrl(base, "my%20notes/note", { path: "a b/c&d.md" }).href).toBe(
      "https://mcp.example/mcp/app/api/my%20notes/note?path=a+b%2Fc%26d.md",
    );
  });
});

describe("sign-in return", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("names the page to come back to", () => {
    const base = new URL("https://mcp.example/mcp/app/");
    expect(signInHref("/mcp/app/grimoire/hub/t/01ABC?x=1", base)).toBe(
      "https://mcp.example/mcp/hub/login?to=app&return=%2Fmcp%2Fapp%2Fgrimoire%2Fhub%2Ft%2F01ABC%3Fx%3D1",
    );
  });

  it("keeps the fragment in the tab and restores it once on the same page", () => {
    const items = new Map<string, string>();
    const storage = {
      getItem: (key: string) => items.get(key) ?? null,
      setItem: (key: string, value: string) => void items.set(key, value),
      removeItem: (key: string) => void items.delete(key),
    } as unknown as Storage;
    const location = { pathname: "/mcp/app/grimoire/n/A", search: "", hash: "#Plan" };
    const replaced: string[] = [];
    vi.stubGlobal("location", location);
    vi.stubGlobal("history", { state: null, replaceState: (_: unknown, __: string, url: string) => replaced.push(url) });
    rememberFragment(storage);
    location.hash = "";
    restoreFragment(storage);
    expect(replaced).toEqual(["/mcp/app/grimoire/n/A#Plan"]);
    restoreFragment(storage);
    expect(replaced).toHaveLength(1);

    // Another page does not take it.
    location.hash = "#Plan";
    rememberFragment(storage);
    location.pathname = "/mcp/app/grimoire/n/B";
    location.hash = "";
    restoreFragment(storage);
    expect(replaced).toHaveLength(1);
  });
});
