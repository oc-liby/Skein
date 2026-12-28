import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "@xterm/xterm/css/xterm.css";
import "./styles/tokens.css";
import "./styles/app.css";
import App from "./App";
import { I18nProvider } from "./i18n";
import { AppStoreProvider } from "./state/store";
import { ThemeProvider } from "./state/theme";
import { resolveTheme, type ThemePreference } from "./utils/theme";

function applyInitialTheme() {
  if (typeof window === "undefined") return;
  const stored = window.localStorage.getItem("skein.theme");
  const preference: ThemePreference =
    stored === "light" || stored === "dark" || stored === "system"
      ? stored
      : "system";
  const systemDark =
    typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : true;
  const resolved = resolveTheme(preference, systemDark);
  document.documentElement.dataset.theme = resolved;
  document.documentElement.style.colorScheme = resolved;
}

applyInitialTheme();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ThemeProvider>
      <I18nProvider>
        <AppStoreProvider>
          <App />
        </AppStoreProvider>
      </I18nProvider>
    </ThemeProvider>
  </StrictMode>,
);
