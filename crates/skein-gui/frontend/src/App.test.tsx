import {
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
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

vi.mock("./pages/RemoteHostsPage", () => ({
  RemoteHostsPage: () => <div data-testid="remote-page" />,
}));

function baseStore(
  activeView: ViewId,
  bridgeOverrides: Record<string, unknown> = {},
) {
  return {
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "data",
      target_kind: "local",
      distribution: null,
      reconnect_attempts: 0,
      last_event_seq: 0,
      protocol_version: 1,
      ...bridgeOverrides,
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
  it("moves primary navigation and global tools into the top menu bar", async () => {
    const user = userEvent.setup();
    mocks.state = baseStore("hosts");
    renderApp();

    expect(screen.getByTestId("hosts-page")).toBeInTheDocument();
    const banner = screen.getByRole("banner");
    const nav = within(banner).getByRole("navigation", {
      name: "main navigation",
    });
    for (const label of [
      "开始",
      "SSH 连接",
      "虚拟局域网",
      "P2P 内网穿透",
      "远程主机",
      "设置",
    ]) {
      expect(
        within(nav).getByRole("button", { name: label }),
      ).toBeInTheDocument();
    }
    expect(
      within(nav).getByRole("button", { name: "SSH 连接" }),
    ).toHaveAttribute("aria-current", "page");
    expect(document.querySelector(".sidebar")).toBeNull();
    const bridgePill = within(banner).getByTitle("本机 · 在线 · pipe");
    expect(bridgePill).toHaveTextContent("本机 · 在线");
    expect(
      within(banner).getByRole("button", { name: /切换主题/ }),
    ).toBeInTheDocument();
    expect(
      within(banner).getByRole("button", { name: /切换语言/ }),
    ).toBeInTheDocument();
    expect(within(banner).getByText("v0.1.1")).toBeInTheDocument();
    expect(within(banner).getByText("IPC v1")).toBeInTheDocument();

    await user.click(within(nav).getByRole("button", { name: "开始" }));
    expect(mocks.state.navigate).toHaveBeenCalledWith("overview");
    await user.click(within(nav).getByRole("button", { name: "远程主机" }));
    expect(mocks.state.navigate).toHaveBeenCalledWith("remote");
    await user.click(within(nav).getByRole("button", { name: "设置" }));
    expect(mocks.state.navigate).toHaveBeenCalledWith("settings");

    expect(
      fireEvent.contextMenu(screen.getByTestId("hosts-page")),
    ).toBe(false);
    expect(
      screen.queryByRole("tablist", { name: "SSH 连接分区" }),
    ).not.toBeInTheDocument();
  });

  it("keeps the shared page toolbar for non-SSH views", () => {
    mocks.state = baseStore("overview");
    renderApp();

    expect(screen.getByTestId("overview-page")).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "开始", level: 1 }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "刷新" }),
    ).toBeInTheDocument();
    expect(
      within(screen.getByRole("banner")).getByRole("button", {
        name: "开始",
      }),
    ).toHaveAttribute("aria-current", "page");
  });

  it("renders the remote hosts workspace from the top menu", () => {
    mocks.state = baseStore("remote");
    renderApp();

    expect(screen.getByTestId("remote-page")).toBeInTheDocument();
    expect(
      within(screen.getByRole("banner")).getByRole("button", {
        name: "远程主机",
      }),
    ).toHaveAttribute("aria-current", "page");
    expect(
      screen.getByRole("heading", { name: "远程主机", level: 1 }),
    ).toBeInTheDocument();
  });

  it("shows the local target and online status in the bridge pill", () => {
    mocks.state = baseStore("overview");
    renderApp();

    const pill = within(screen.getByRole("banner")).getByTitle(
      "本机 · 在线 · pipe",
    );
    expect(pill).toHaveTextContent("本机 · 在线");
    expect(pill).toHaveAttribute("aria-label", "本机 · 在线");
    expect(pill.querySelector(".bridge-dot")).toHaveClass("online");
  });

  it.each([
    ["connecting", "connecting", "本机 · 连接中", "pending"],
    ["reconnecting", "reconnecting", "本机 · 重连中", "pending"],
    ["offline", "disconnected", "本机 · 离线", "offline"],
  ] as const)(
    "keeps the local target for the %s bridge state",
    (_name, state, label, dotClass) => {
      mocks.state = baseStore("overview", {
        daemon_connected: false,
        state,
        endpoint: "local-pipe",
      });
      renderApp();

      const pill = within(screen.getByRole("banner")).getByTitle(
        `${label} · local-pipe`,
      );
      expect(pill).toHaveTextContent(label);
      expect(pill).toHaveAttribute("aria-label", label);
      expect(pill.querySelector(".bridge-dot")).toHaveClass(dotClass);
    },
  );

  it("shows WSL and its distribution when connected", () => {
    mocks.state = baseStore("overview", {
      target_kind: "wsl",
      distribution: "Kali",
      endpoint: "wsl-pipe",
    });
    renderApp();

    const pill = within(screen.getByRole("banner")).getByTitle(
      "WSL · Kali · 在线 · wsl-pipe",
    );
    expect(pill).toHaveTextContent("WSL · Kali · 在线");
    expect(pill).toHaveAttribute("aria-label", "WSL · Kali · 在线");
    expect(pill.querySelector(".bridge-dot")).toHaveClass("online");
  });

  it.each([
    ["connecting", "connecting", "WSL · Kali · 连接中", "pending"],
    ["reconnecting", "reconnecting", "WSL · Kali · 重连中", "pending"],
    ["offline", "disconnected", "WSL · Kali · 离线", "offline"],
  ] as const)(
    "keeps the WSL distribution for the %s bridge state",
    (_name, state, label, dotClass) => {
      mocks.state = baseStore("overview", {
        daemon_connected: false,
        state,
        target_kind: "wsl",
        distribution: "Kali",
        endpoint: "wsl-pipe",
      });
      renderApp();

      const pill = within(screen.getByRole("banner")).getByTitle(
        `${label} · wsl-pipe`,
      );
      expect(pill).toHaveTextContent(label);
      expect(pill).toHaveAttribute("aria-label", label);
      expect(pill.querySelector(".bridge-dot")).toHaveClass(dotClass);
    },
  );

  it("localizes the local and WSL statuses in English", () => {
    window.localStorage.setItem("skein.language", "en");
    mocks.state = baseStore("overview");
    renderApp();

    const localPill = within(screen.getByRole("banner")).getByTitle(
      "Local · online · pipe",
    );
    expect(localPill).toHaveTextContent("Local · online");
    cleanup();

    mocks.state = baseStore("overview", {
      daemon_connected: false,
      state: "reconnecting",
      target_kind: "wsl",
      distribution: "Kali",
      endpoint: "wsl-pipe",
    });
    renderApp();

    const wslPill = within(screen.getByRole("banner")).getByTitle(
      "WSL · Kali · reconnecting · wsl-pipe",
    );
    expect(wslPill).toHaveTextContent("WSL · Kali · reconnecting");
    expect(wslPill.querySelector(".bridge-dot")).toHaveClass("pending");
  });
});
