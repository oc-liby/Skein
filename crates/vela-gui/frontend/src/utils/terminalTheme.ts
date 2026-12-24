import type { ITheme } from "@xterm/xterm";
import type { ResolvedTheme } from "./theme";

export function terminalTheme(theme: ResolvedTheme): ITheme {
  if (theme === "dark") {
    return {
      background: "#071019",
      foreground: "#dbeaf4",
      cursor: "#35d6c4",
      cursorAccent: "#071019",
      selectionBackground: "rgba(53, 214, 196, 0.28)",
      black: "#0b1722",
      red: "#ff7e7e",
      green: "#5ee2a0",
      yellow: "#f3b562",
      blue: "#66aefc",
      magenta: "#b59cff",
      cyan: "#35d6c4",
      white: "#d7e6f2",
      brightBlack: "#4f6679",
      brightRed: "#ff9a9a",
      brightGreen: "#8af0bb",
      brightYellow: "#ffd08a",
      brightBlue: "#95c4ff",
      brightMagenta: "#cbb8ff",
      brightCyan: "#72e8db",
      brightWhite: "#f5fbff",
    };
  }
  return {
    background: "#fbfdff",
    foreground: "#16232e",
    cursor: "#0a7f73",
    cursorAccent: "#fbfdff",
    selectionBackground: "rgba(10, 127, 115, 0.18)",
    black: "#1f2937",
    red: "#b91c1c",
    green: "#15803d",
    yellow: "#a16207",
    blue: "#1d4ed8",
    magenta: "#7e22ce",
    cyan: "#0e7490",
    white: "#64748b",
    brightBlack: "#7b8fa0",
    brightRed: "#dc2626",
    brightGreen: "#16a34a",
    brightYellow: "#ca8a04",
    brightBlue: "#3b82f6",
    brightMagenta: "#9333ea",
    brightCyan: "#0891b2",
    brightWhite: "#0f1f2c",
  };
}
