import { describe, expect, it } from "vitest";
import { completeCode, expiryLabel, pairUrl, tidyCode } from "./pair";

describe("pair", () => {
  it("tidies typed codes", () => {
    expect(tidyCode("wdjb mjht")).toBe("WDJB-MJHT");
    expect(tidyCode("WDJB-MJHT")).toBe("WDJB-MJHT");
    expect(tidyCode("wd")).toBe("WD");
    expect(completeCode(tidyCode("wdjbmjht"))).toBe(true);
    expect(completeCode(tidyCode("wdjbmjh"))).toBe(false);
  });

  it("calls the hub API beside the app", () => {
    expect(pairUrl(new URL("https://mcp.example.test/mcp/app/"), "claim").href).toBe(
      "https://mcp.example.test/mcp/hub/api/pair/claim",
    );
  });

  it("names expiry presets", () => {
    expect(expiryLabel("365d")).toBe("1 year");
    expect(expiryLabel("2w")).toBe("2w");
  });
});
