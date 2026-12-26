import { describe, expect, it } from "vitest";
import { labelColor, PALETTE, peerClass } from "./editor";

describe("peer colors", () => {
  it("names a class per palette entry, whatever the case", () => {
    expect(peerClass("#e6194b")).toBe("peer-0");
    expect(peerClass("#800000")).toBe("peer-11");
    expect(peerClass("#4363D8")).toBe("peer-2");
    expect(peerClass("#123456")).toBe("peer-x");
    expect(peerClass(undefined)).toBe("peer-x");
  });

  it("labels every palette color legibly (WCAG AA, 4.5:1)", () => {
    const luminance = (color: string): number => {
      const [r, g, b] = [1, 3, 5].map((at) => {
        const channel = parseInt(color.slice(at, at + 2), 16) / 255;
        return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
      }) as [number, number, number];
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    for (const color of [...PALETTE, "#30bced"]) {
      const [a, b] = [luminance(color), luminance(labelColor(color))].sort((x, y) => y - x) as [number, number];
      expect((a + 0.05) / (b + 0.05), color).toBeGreaterThanOrEqual(4.5);
    }
  });
});
