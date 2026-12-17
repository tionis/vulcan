import { describe, expect, it } from "vitest";
import { ago } from "./time";

const now = new Date("2026-12-17T12:00:00Z");

describe("ago", () => {
  it("names the largest unit that fits", () => {
    expect(ago("2026-12-14T11:00:00Z", now, "en")).toBe("3 days ago");
    expect(ago("2026-12-17T10:30:00+00:00", now, "en")).toBe("1 hour ago");
    expect(ago("2026-12-17T11:59:30Z", now, "en")).toBe("now");
    expect(ago("2025-11-01T00:00:00Z", now, "en")).toBe("last year");
  });

  it("leaves what it cannot read alone", () => {
    expect(ago("someday", now, "en")).toBe("someday");
  });
});
