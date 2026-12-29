import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ForwardView, Health, Host, NetworkStatus } from "../api/types";
import { I18nProvider } from "../i18n";
import { OverviewPage } from "./OverviewPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  navigate: vi.fn(),
  openHostSession: vi.fn(),
  refreshHealth: vi.fn(),
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

function baseState(overrides: Record<string, unknown> = {}) {
  return {
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "data",
      reconnect_attempts: 0,
      last_event_seq: 0,
    },
    health: { pid: 4242, status: "ok" } as Health,
    hosts: [] as Host[],
    networkStatus: null as NetworkStatus | null,
    forwards: [] as ForwardView[],
    navigate: mocks.navigate,
    openHostSession: mocks.openHostSession,
    refreshHealth: mocks.refreshHealth,
    ...overrides,
  };
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.navigate.mockReset();
  mocks.openHostSession.mockReset().mockResolvedValue(true);
  mocks.refreshHealth.mockReset().mockResolvedValue(undefined);
  mocks.state = baseState();
});

afterEach(cleanup);

describe("OverviewPage", () => {
  it("renders three task cards, compact status and the empty host guide", async () => {
    const user = userEvent.setup();
    render(
      <I18nProvider>
        <OverviewPage />
      </I18nProvider>,
    );

    expect(
      screen.getByRole("heading", { name: "连接 SSH" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "组虚拟局域网" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "P2P 内网穿透" }),
    ).toBeInTheDocument();
    expect(screen.getByText("未创建")).toBeInTheDocument();
    expect(screen.getByText("0 个")).toBeInTheDocument();
    expect(screen.getByText("还没有 SSH 主机")).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "新建第一台主机" }),
    );
    expect(mocks.navigate).toHaveBeenCalledWith("hosts", "new-host");
  });

  it("shows network details, active forwards and recent hosts with one-click connect", async () => {
    const user = userEvent.setup();
    const host = {
      id: "host_1",
      name: "Prod",
      username: "deploy",
      hostname: "prod.example.com",
      port: 22,
      updated_at: "2026-12-28T12:00:00Z",
    } as Host;
    const networkStatus = {
      network_name: "team",
      virtual_interface: {
        present: true,
        interface_name: "Skein",
        up: true,
        local_virtual_ip: "10.88.0.2",
      },
      local_node: { virtual_ip: "10.88.0.2" },
    } as unknown as NetworkStatus;
    mocks.state = baseState({
      hosts: [host],
      networkStatus,
      forwards: [
        { status: "active" },
        { status: "stopped" },
      ] as ForwardView[],
    });

    render(
      <I18nProvider>
        <OverviewPage />
      </I18nProvider>,
    );

    expect(screen.getByText("Skein")).toBeInTheDocument();
    expect(screen.getByText("10.88.0.2")).toBeInTheDocument();
    expect(screen.getByText("1 个")).toBeInTheDocument();
    expect(screen.getByText("Prod")).toBeInTheDocument();
    expect(screen.getByText("deploy@prod.example.com:22")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "连接" }));
    expect(mocks.openHostSession).toHaveBeenCalledWith(host);
  });
});
