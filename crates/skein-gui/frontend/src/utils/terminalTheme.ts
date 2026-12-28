import type { ITheme } from "@xterm/xterm";
import type { ResolvedTheme } from "./theme";

export function terminalTheme(theme: ResolvedTheme): ITheme {
  if (theme === "dark") {
    return {
      background: "#0c0e12",
      foreground: "#e2e6eb",
      cursor: "#8590ff",
      cursorAccent: "#0c0e12",
      selectionBackground: "rgba(133, 144, 255, 0.26)",
      black: "#7b8494",
      red: "#f07167",
      green: "#4cc38a",
      yellow: "#d9a036",
      blue: "#8590ff",
      magenta: "#c59bff",
      cyan: "#56c8d8",
      white: "#cfd5de",
      brightBlack: "#949daf",
      brightRed: "#ff8f86",
      brightGreen: "#74d6a5",
      brightYellow: "#e9b85b",
      brightBlue: "#a3acff",
      brightMagenta: "#d5b4ff",
      brightCyan: "#7ed9e6",
      brightWhite: "#f3f5f8",
    };
  }
  return {
    background: "#fbfcfd",
    foreground: "#171a1f",
    cursor: "#4f46e5",
    cursorAccent: "#fbfcfd",
    selectionBackground: "rgba(79, 70, 229, 0.18)",
    black: "#171a1f",
    red: "#b42318",
    green: "#157347",
    yellow: "#8a5600",
    blue: "#3554c8",
    magenta: "#6d4ad8",
    cyan: "#0f6480",
    white: "#5f6876",
    brightBlack: "#5f6876",
    brightRed: "#9a1c12",
    brightGreen: "#0f5c38",
    brightYellow: "#704500",
    brightBlue: "#2a46ad",
    brightMagenta: "#5938bd",
    brightCyan: "#0c5269",
    brightWhite: "#171a1f",
  };
}
