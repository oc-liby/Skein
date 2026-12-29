import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ViewId } from "./state/store";
import App from "./App";
import { I18nProvider } from "./i18n";
import { ThemeProvider } from "./state/theme";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
}));

vi.mock("./state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("./components/Toasts", () => ({
  Toasts: () => null,
}));

vi.mock("./pages/hosts/HostsPage", () => ({
  HostsPage: () => <div data-testid="hosts-page" />,
}));

vi.mock("./pages/OverviewPage", () => ({
  OverviewPage: () => <div data-testid="overview-page" />,
}));

function baseStore(activeView: ViewId) {
  return {
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "data",
      reconnect_attempts: 0,
      last_event_seq: 0,
      protocol_version: 1,
    },
    bridgeStatusKnown: true,
    daemonControl: null,
    daemonStarting: false,
    health: null,
    versionInfo: null,
    hosts: [],
    forwards: [],
    activeView,
    navigate: vi.fn(),
    refreshAll: vi.fn().mockResolvedValue(undefined),
    refreshing: false,
    lastRefreshAt: null,
    reconnectBridge: vi.fn().mockResolvedValue(undefined),
    startDaemon: vi.fn().mockResolvedValue(undefined),
  };
}

function renderApp() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <App />
      </I18nProvider>
    </ThemeProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
});

afterEach(cleanup);

describe("App", () => {
  it("leaves the SSH workspace menu bar to HostsPage without old sub-tabs", () => {
    mocks.state = baseStore("hosts");
    renderApp();

    expect(screen.getByTestId("hosts-page")).toBeInTheDocument();
    expect(screen.queryByRole("banner")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("tablist", { name: "SSH 连接分区" }),
    ).not.toBeInTheDocument();
  });

  it("keeps the shared top bar for non-SSH views", () => {
    mocks.state = baseStore("overview");
    renderApp();

    expect(screen.getByTestId("overview-page")).toBeInTheDocument();
    const banner = screen.getByRole("banner");
    expect(
      screen.getByRole("heading", { name: "开始", level: 1 }),
    ).toBeInTheDocument();
    expect(banner).toBeInTheDocument();
  });
});
