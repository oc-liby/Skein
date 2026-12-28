import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { en, zh, type MessageKey } from "./messages";

export type Language = "zh" | "en";

interface I18nContextValue {
  language: Language;
  locale: string;
  setLanguage: (language: Language) => void;
  toggleLanguage: () => void;
  t: (key: MessageKey, vars?: Record<string, string | number>) => string;
  tDynamic: (
    key: string,
    fallback?: string,
    vars?: Record<string, string | number>,
  ) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);
const STORAGE_KEY = "skein.language";

function initialLanguage(): Language {
  if (typeof window === "undefined") return "zh";
  const stored = window.localStorage.getItem(STORAGE_KEY);
  if (stored === "zh" || stored === "en") return stored;
  const browser = window.navigator.language.toLowerCase();
  return browser.startsWith("zh") ? "zh" : "en";
}

function interpolate(
  template: string,
  vars?: Record<string, string | number>,
): string {
  if (!vars) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) => {
    const value = vars[name];
    return value === undefined ? match : String(value);
  });
}

export function I18nProvider({ children }: { children: ReactNode }) {
  const [language, setLanguageState] = useState<Language>(initialLanguage);
  const messages = language === "zh" ? zh : en;
  const locale = language === "zh" ? "zh-CN" : "en-US";

  useEffect(() => {
    document.documentElement.lang = locale;
    window.localStorage.setItem(STORAGE_KEY, language);
  }, [language, locale]);

  const setLanguage = useCallback((next: Language) => {
    setLanguageState(next);
  }, []);

  const toggleLanguage = useCallback(() => {
    setLanguageState((current) => (current === "zh" ? "en" : "zh"));
  }, []);

  const t = useCallback(
    (key: MessageKey, vars?: Record<string, string | number>) =>
      interpolate(messages[key] ?? key, vars),
    [messages],
  );

  const tDynamic = useCallback(
    (key: string, fallback?: string, vars?: Record<string, string | number>) => {
      if (key in messages) {
        return interpolate(
          messages[key as MessageKey],
          vars,
        );
      }
      return interpolate(fallback ?? key, vars);
    },
    [messages],
  );

  const value = useMemo<I18nContextValue>(
    () => ({
      language,
      locale,
      setLanguage,
      toggleLanguage,
      t,
      tDynamic,
    }),
    [language, locale, setLanguage, toggleLanguage, t, tDynamic],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  const context = useContext(I18nContext);
  if (!context) {
    throw new Error("useI18n must be used within I18nProvider");
  }
  return context;
}

export type { MessageKey };
