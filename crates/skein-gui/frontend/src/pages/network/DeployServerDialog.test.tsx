import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  Host,
  NetworkServer,
  NetworkServerDeployResult,
} from "../../api/types";
import { I18nProvider } from "../../i18n";
import { DeployServerDialog } from "./DeployServerDialog";

const NETWORK_ID = "net_00000000000000000000000000000001";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  networkServerDeploy: vi.fn(),
}));

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    networkServerDeploy: mocks.networkServerDeploy,
  },
}));

vi.mock("../../api/client", () => ({
  errorMessage: (error: unknown) =>
    error instanceof Error ? error.message : String(error),
}));

function makeHost(): Host {
  return {
    id: "host_00000000000000000000000000000001",
    name: "edge",
    username: "ops",
    hostname: "203.0.113.10",
    port: 22,
  } as Host;
}

function makeServer(): NetworkServer {
  return {
    id: "nsrv_00000000000000000000000000000001",
    name: "edge-relay",
    coordination_url: "quic://vpn.example.com:7443",
    relay_url: "quic://vpn.example.com:7444",
    failover_coordination_urls: [],
    failover_relay_urls: [],
    ca_file: "/data/servers/x/ca.crt",
    network_id: NETWORK_ID,
    network_name: "office",
    admin_url: "https://127.0.0.1:41000",
    admin_cert_file: "/data/servers/x/admin.crt",
    admin_key_file: "/data/servers/x/admin.key",
    admin_ca_file: "/data/servers/x/admin-ca.crt",
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T00:00:00Z",
  };
}

function makeDeployResult(): NetworkServerDeployResult {
  const server = makeServer();
  return {
    host_id: "host_00000000000000000000000000000001",
    server,
    public_host: "vpn.example.com",
    network_id: NETWORK_ID,
    network_name: "office",
    coordination_url: server.coordination_url,
    relay_url: server.relay_url,
    admin_url: server.admin_url!,
    ca_file: server.ca_file!,
    admin_cert_file: server.admin_cert_file!,
    admin_key_file: server.admin_key_file!,
    admin_ca_file: server.admin_ca_file!,
    remote_binary_path: "/home/ops/.local/bin/skein-server",
    remote_data_dir: "/home/ops/.local/share/skein-server",
    log_file: "/home/ops/.local/share/skein-server/skein-server.log",
    pid: 4242,
    ready: true,
  };
}

function baseState(overrides: Record<string, unknown> = {}) {
  return {
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "/tmp/skein",
      reconnect_attempts: 0,
      last_event_seq: 0,
    },
    waitForOperation: vi.fn().mockResolvedValue({
      status: "succeeded",
      result: makeDeployResult(),
    }),
    showToast: vi.fn(),
    navigate: vi.fn(),
    ...overrides,
  };
}

function renderDialog({
  host = makeHost(),
  onClose = vi.fn<() => void>(),
  onDeployed = vi.fn<(result: NetworkServerDeployResult) => void>(),
  onConnect = vi.fn<(server: NetworkServer) => void>(),
}: {
  host?: Host | null;
  onClose?: () => void;
  onDeployed?: (result: NetworkServerDeployResult) => void;
  onConnect?: (server: NetworkServer) => void;
} = {}) {
  return render(
    <I18nProvider>
      <DeployServerDialog
        initialHost={host}
        hosts={host ? [host] : []}
        onClose={onClose}
        onDeployed={onDeployed}
        onConnect={onConnect}
      />
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.networkServerDeploy.mockReset();
  mocks.state = baseState();
});

afterEach(cleanup);

describe("DeployServerDialog", () => {
  it("deploys with editable public host and returns server connection parameters", async () => {
    const user = userEvent.setup();
    const host = makeHost();
    const onDeployed = vi.fn();
    const onConnect = vi.fn();
    mocks.networkServerDeploy.mockResolvedValue({
      operation_id: "op_server_deploy",
      result: { id: "op_server_deploy" },
    });
    renderDialog({ host, onDeployed, onConnect });

    const publicHostInput = screen.getByPlaceholderText("203.0.113.10");
    expect(publicHostInput).toHaveValue("203.0.113.10");
    await user.clear(publicHostInput);
    await user.type(publicHostInput, "vpn.example.com");
    const forceCheckbox = screen.getByRole("checkbox", {
      name: /覆盖远端已安装的服务器/,
    });
    expect(forceCheckbox.closest("details")).toBeNull();
    expect(forceCheckbox).toBeEnabled();
    expect(forceCheckbox).not.toBeChecked();
    await user.click(forceCheckbox);
    await user.click(
      screen.getByRole("button", { name: "一键部署中继服务器" }),
    );

    await waitFor(() =>
      expect(mocks.networkServerDeploy).toHaveBeenCalledWith(
        expect.objectContaining({
          host_id: host.id,
          name: "edge",
          public_host: "vpn.example.com",
          network_name: "default",
          server_binary_path: null,
          remote_data_dir: null,
          force: true,
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    expect(mocks.state.waitForOperation).toHaveBeenCalledWith(
      "op_server_deploy",
      180_000,
    );

    const panel = await screen.findByRole("region", {
      name: "部署结果与连接参数",
    });
    const panelQueries = within(panel);
    expect(panelQueries.getByText("quic://vpn.example.com:7443")).toBeInTheDocument();
    expect(panelQueries.getByText("quic://vpn.example.com:7444")).toBeInTheDocument();
    expect(panelQueries.getByText(NETWORK_ID)).toBeInTheDocument();
    expect(panelQueries.getByText("https://127.0.0.1:41000")).toBeInTheDocument();
    expect(panelQueries.getByText("/data/servers/x/admin.key")).toBeInTheDocument();
    expect(onDeployed).toHaveBeenCalledWith(
      expect.objectContaining({
        server: expect.objectContaining({ name: "edge-relay" }),
      }),
    );
    expect(mocks.state.showToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "中继服务器已部署并保存到服务器列表",
      }),
    );

    await user.click(screen.getByRole("button", { name: "立即连接" }));
    expect(onConnect).toHaveBeenCalledWith(
      expect.objectContaining({ name: "edge-relay" }),
    );
  });

  it("does not save or return parameters when deployment fails", async () => {
    const user = userEvent.setup();
    const onDeployed = vi.fn();
    mocks.networkServerDeploy.mockResolvedValue({
      operation_id: "op_failed",
      result: { id: "op_failed" },
    });
    mocks.state = baseState({
      waitForOperation: vi.fn().mockResolvedValue({
        status: "failed",
        error: { code: "unavailable", message: "quickstart failed" },
      }),
    });
    renderDialog({ onDeployed });

    await user.click(
      screen.getByRole("button", { name: "一键部署中继服务器" }),
    );
    expect(await screen.findByText("quickstart failed")).toBeInTheDocument();
    expect(onDeployed).not.toHaveBeenCalled();
    expect(
      screen.queryByRole("region", { name: "部署结果与连接参数" }),
    ).not.toBeInTheDocument();
    expect(mocks.state.showToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "部署中继服务器失败" }),
    );
  });
});
