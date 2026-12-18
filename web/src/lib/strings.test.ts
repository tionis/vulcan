import { describe, expect, it } from "vitest";
import { formatDate, t } from "./strings";

describe("strings", () => {
  it("fills placeholders and leaves unknown ones", () => {
    expect(t("folder.count", { count: 3 })).toBe("3 pages");
    expect(t("note.outside", {})).toBe("Outside {site}:");
  });

  it("formats dates through Intl and keeps what it cannot read", () => {
    expect(formatDate("2026-12-18T10:00:00Z")).toMatch(/2026/);
    expect(formatDate("not a date")).toBe("not a date");
  });
});
