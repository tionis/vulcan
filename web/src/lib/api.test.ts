import { describe, expect, it } from "vitest";
import { apiUrl } from "./api";

describe("apiUrl", () => {
  it("addresses routes below the app's base with encoded parameters", () => {
    const base = new URL("https://mcp.example/mcp/app/");
    expect(apiUrl(base, "me").href).toBe("https://mcp.example/mcp/app/api/me");
    expect(apiUrl(base, "my%20notes/note", { path: "a b/c&d.md" }).href).toBe(
      "https://mcp.example/mcp/app/api/my%20notes/note?path=a+b%2Fc%26d.md",
    );
  });
});
