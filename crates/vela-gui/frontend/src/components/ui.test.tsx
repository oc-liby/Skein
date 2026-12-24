import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { I18nProvider, useI18n } from "../i18n";
import { EmptyState, JsonBlock, ProgressBar, StatusBadge, statusTone } from "./ui";

afterEach(cleanup);

describe("UI primitives", () => {
  it("renders status badges, progress bars and JSON blocks", () => {
    render(
      <div>
        <StatusBadge tone="success" dot pulse>
          Connected
        </StatusBadge>
        <ProgressBar value={0.42} animated />
        <JsonBlock value={{ ok: true }} />
      </div>,
    );
    expect(screen.getByText("Connected")).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "42");
    expect(screen.getByText(/"ok": true/)).toBeInTheDocument();
  });

  it("renders empty states with actions", () => {
    render(
      <EmptyState
        title="Nothing here"
        description="Create something"
        action={<button type="button">Create</button>}
      />,
    );
    expect(screen.getByText("Nothing here")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create" })).toBeInTheDocument();
  });

  it("maps network and forward states to stable badge tones", () => {
    expect(statusTone("direct")).toBe("success");
    expect(statusTone("relayed")).toBe("info");
    expect(statusTone("connecting")).toBe("warning");
    expect(statusTone("unreachable")).toBe("danger");
    expect(statusTone("degraded")).toBe("warning");
    expect(statusTone("active")).toBe("success");
    expect(statusTone("stopped")).toBe("neutral");
  });
});

function LanguageProbe() {
  const { t, toggleLanguage } = useI18n();
  return (
    <div>
      <span>{t("nav.overview")}</span>
      <button type="button" onClick={toggleLanguage}>
        switch
      </button>
    </div>
  );
}

describe("I18nProvider", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("switches between Chinese and English", async () => {
    const user = userEvent.setup();
    render(
      <I18nProvider>
        <LanguageProbe />
      </I18nProvider>,
    );
    const initial =
      window.navigator.language.toLowerCase().startsWith("zh") ? "总览" : "Overview";
    expect(screen.getByText(initial)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "switch" }));
    const toggled = initial === "总览" ? "Overview" : "总览";
    expect(screen.getByText(toggled)).toBeInTheDocument();
  });
});
