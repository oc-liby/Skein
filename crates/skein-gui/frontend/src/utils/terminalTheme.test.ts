import { describe, expect, it } from "vitest";
import { terminalTheme } from "./terminalTheme";

describe("terminal theme palette", () => {
  it("uses a light background with dark text in the light theme", () => {
    const light = terminalTheme("light");
    expect(light.background).toBe("#fbfcfd");
    expect(light.foreground).toBe("#171a1f");
    expect(light.cursor).toBe("#4f46e5");
    expect(light.selectionBackground).toBe("rgba(79, 70, 229, 0.18)");
  });

  it.each(["light", "dark"] as const)(
    "keeps every %s ANSI color readable on the terminal background",
    (theme) => {
      const palette = terminalTheme(theme);
      const background = palette.background as string;
      const channels = (hex: string) =>
        [0, 2, 4].map((offset) => {
          const channel =
            Number.parseInt(hex.replace("#", "").slice(offset, offset + 2), 16) /
            255;
          return channel <= 0.03928
            ? channel / 12.92
            : ((channel + 0.055) / 1.055) ** 2.4;
        });
      const luminance = (hex: string) => {
        const [red, green, blue] = channels(hex);
        return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
      };
      const contrast = (first: string, second: string) =>
        (Math.max(luminance(first), luminance(second)) + 0.05) /
        (Math.min(luminance(first), luminance(second)) + 0.05);
      const ansiKeys = [
        "foreground",
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "brightBlack",
        "brightRed",
        "brightGreen",
        "brightYellow",
        "brightBlue",
        "brightMagenta",
        "brightCyan",
        "brightWhite",
      ] as const;

      for (const key of ansiKeys) {
        expect(
          contrast(palette[key] as string, background),
          key,
        ).toBeGreaterThanOrEqual(4.5);
      }
    },
  );

  it("uses the flat v2 terminal palette in the dark theme", () => {
    const dark = terminalTheme("dark");
    expect(dark.background).toBe("#0c0e12");
    expect(dark.foreground).toBe("#e2e6eb");
    expect(dark.cursor).toBe("#8590ff");
    expect(dark.selectionBackground).toBe("rgba(133, 144, 255, 0.26)");
  });
});
