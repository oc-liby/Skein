import { describe, expect, it } from "vitest";
import { terminalTheme } from "./terminalTheme";

describe("terminal theme palette", () => {
  it("uses a light background with dark text in the light theme", () => {
    const light = terminalTheme("light");
    expect(light.background).toBe("#f9fbff");
    expect(light.foreground).toBe("#1f2329");
    expect(light.cursor).toBe("#3f5fe0");
    expect(light.selectionBackground).toBe("rgba(77, 107, 254, 0.18)");
  });

  it("keeps every light ANSI color readable on the terminal background", () => {
    const light = terminalTheme("light");
    const background = light.background as string;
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
      expect(contrast(light[key] as string, background), key).toBeGreaterThanOrEqual(
        4.5,
      );
    }
  });

  it("keeps the dark palette unchanged in the dark theme", () => {
    const dark = terminalTheme("dark");
    expect(dark.background).toBe("#071019");
    expect(dark.foreground).toBe("#dbeaf4");
    expect(dark.cursor).toBe("#35d6c4");
  });
});
