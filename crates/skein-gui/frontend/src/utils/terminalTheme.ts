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
    background: "#f9fbff",
    foreground: "#1f2329",
    cursor: "#3f5fe0",
    cursorAccent: "#f9fbff",
    selectionBackground: "rgba(77, 107, 254, 0.18)",
    black: "#1f2329",
    red: "#c23232",
    green: "#0f7a52",
    yellow: "#8a5600",
    blue: "#3654d8",
    magenta: "#6d4ad8",
    cyan: "#0f6480",
    white: "#5b6472",
    brightBlack: "#646a73",
    brightRed: "#a82626",
    brightGreen: "#0c6a47",
    brightYellow: "#744700",
    brightBlue: "#2f4bc4",
    brightMagenta: "#5938bd",
    brightCyan: "#0b5670",
    brightWhite: "#1f2329",
  };
}
