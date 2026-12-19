import { describe, expect, it } from "vitest";
import { formatDate, t } from "./strings";

describe("strings", () => {
  it("fills placeholders and leaves unknown ones", () => {
    expect(t("folder.count", { count: 3 })).toBe("3 pages");
    expect(t("note.outside", {})).toBe("Outside {site}:");
  });

  it("says what the hub badge counts", () => {
    expect(t("nav.unread", { count: 25 })).toBe("25 unread in your inbox");
    expect(t("hub.inboxCount", { count: 25 })).toBe("Inbox (25)");
  });

  it("formats dates through Intl and keeps what it cannot read", () => {
    expect(formatDate("2026-12-18T10:00:00Z")).toMatch(/2026/);
    expect(formatDate("not a date")).toBe("not a date");
  });
});
