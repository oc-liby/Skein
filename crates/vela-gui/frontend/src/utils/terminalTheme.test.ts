import { describe, expect, it } from "vitest";
import { terminalTheme } from "./terminalTheme";

describe("terminal theme palette", () => {
  it("uses a light background with dark text in the light theme", () => {
    const light = terminalTheme("light");
    expect(light.background).toBe("#fbfdff");
    expect(light.foreground).toBe("#16232e");
    expect(light.cursor).toBe("#0a7f73");
    expect(light.selectionBackground).toBe("rgba(10, 127, 115, 0.18)");
  });

  it("keeps the dark palette unchanged in the dark theme", () => {
    const dark = terminalTheme("dark");
    expect(dark.background).toBe("#071019");
    expect(dark.foreground).toBe("#dbeaf4");
    expect(dark.cursor).toBe("#35d6c4");
  });
});
