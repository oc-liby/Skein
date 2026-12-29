import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  EventEnvelope,
  ForwardTrafficHistory,
  ForwardView,
  NetworkStatus,
  ServiceProxyStatus,
  ServiceSpec,
} from "../api/types";
import { I18nProvider } from "../i18n";
import { emptyTargetPolicy } from "../utils/forwardWizard";
import { ForwardPage } from "./ForwardPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  serviceCreate: vi.fn(),
  serviceUpdate: vi.fn(),
  serviceDelete: vi.fn(),
  forwardCreate: vi.fn(),
  forwardUpdate: vi.fn(),
  forwardDelete: vi.fn(),
  forwardStart: vi.fn(),
  forwardStop: vi.fn(),
  forwardTrafficHistory: vi.fn(),
  copyText: vi.fn(),
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../api/daemon", () => ({
  daemonApi: {
    serviceCreate: mocks.serviceCreate,
    serviceUpdate: mocks.serviceUpdate,
    serviceDelete: mocks.serviceDelete,
    forwardCreate: mocks.forwardCreate,
    forwardUpdate: mocks.forwardUpdate,
    forwardDelete: mocks.forwardDelete,
    forwardStart: mocks.forwardStart,
    forwardStop: mocks.forwardStop,
    forwardTrafficHistory: mocks.forwardTrafficHistory,
  },
}));

vi.mock("../api/client", () => ({
  errorMessage: (error: unknown) =>
    error instanceof Error ? error.message : String(error),
}));

vi.mock("../utils/clipboard", () => ({
  copyTextToClipboard: mocks.copyText,
}));

function outcome<T>(result: T) {
  return {
    result,
    meta: {
      server_version: "0.1.0",
      protocol_version: 1,
      duration_ms: 1,
      dry_run: false,
      idempotent_replay: false,
    },
  };
}

function makeNode(overrides: Record<string, unknown> = {}) {
  return {
    network_id: "net_1",
    node_id: "node_1",
    node_name: "alpha",
    tenant_id: "tenant_1",
    virtual_ip: "10.88.0.2",
    online: true,
    capabilities: ["tun"],
    candidates: [],
    updated_at: "2026-12-29T00:00:00Z",
    ...overrides,
  };
}

function makeStatus(overrides: Partial<NetworkStatus> = {}): NetworkStatus {
  return {
    network_id: "net_1",
    network_name: "office-net",
    virtual_cidr: "10.88.0.0/24",
    runtime: "connected",
    virtual_interface: {
      present: true,
      up: true,
      routes_installed: true,
      interface_name: "Skein",
      local_virtual_ip: "10.88.0.1",
    },
    peers: [],
    nodes: [makeNode() as NetworkStatus["nodes"][number]],
    service_proxies: [],
    summary: {
      total_nodes: 1,
      online_nodes: 1,
      direct_peers: 0,
      relayed_peers: 0,
      unreachable_peers: 0,
      connecting_peers: 0,
    },
    updated_at: "2026-12-29T00:00:00Z",
    seq: 1,
    ...overrides,
  };
}

function makeService(overrides: Partial<ServiceSpec> = {}): ServiceSpec {
  return {
    id: "svc_1",
    network_id: "net_1",
    name: "alpha-8080",
    node_id: "node_1",
    protocol: "tcp",
    remote_virtual_ip: "10.88.0.2",
    remote_port: 8080,
    policy: emptyTargetPolicy(),
    target_binding: { mode: "virtual_ip" },
    revision: 1,
    created_at: "2026-12-29T00:00:00Z",
    updated_at: "2026-12-29T00:00:00Z",
    ...overrides,
  };
}

function makeForward(overrides: Partial<ForwardView> = {}): ForwardView {
  return {
    id: "fwd_1",
    name: "alpha-8080",
    network_id: "net_1",
    service_id: "svc_1",
    node_id: "node_1",
    protocol: "tcp",
    bind_address: "127.0.0.1",
    local_port: 8080,
    remote_virtual_ip: "10.88.0.2",
    remote_port: 8080,
    target_binding: { mode: "virtual_ip" },
    enabled: true,
    status: "active",
    peer_path: "direct",
    max_connections: 128,
    idle_timeout_ms: 300_000,
    allow_non_loopback: false,
    revision: 1,
    created_at: "2026-12-29T00:00:00Z",
    updated_at: "2026-12-29T00:00:00Z",
    stats: {
      connections_active: 2,
      connections_total: 5,
      connections_rejected: 0,
      bytes_sent: 1024,
      bytes_received: 2048,
      datagrams_sent: 0,
      datagrams_received: 0,
      updated_at: "2026-12-29T00:00:00Z",
    },
    ...overrides,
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
      last_event_seq: 1,
    },
    networkStatus: makeStatus(),
    services: [] as ServiceSpec[],
    forwards: [] as ForwardView[],
    forwardSeq: 1,
    serviceProxies: {} as Record<string, ServiceProxyStatus>,
    eventFeed: [] as EventEnvelope[],
    refreshNetwork: vi.fn().mockResolvedValue(undefined),
    refreshServices: vi.fn().mockResolvedValue(undefined),
    refreshForwards: vi.fn().mockResolvedValue(undefined),
    showToast: vi.fn(),
    navigate: vi.fn(),
    intent: null,
    clearIntent: vi.fn(),
    ...overrides,
  };
}

function renderPage() {
  return render(
    <I18nProvider>
      <ForwardPage />
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.serviceCreate.mockReset();
  mocks.serviceUpdate.mockReset();
  mocks.serviceDelete.mockReset();
  mocks.forwardCreate.mockReset();
  mocks.forwardUpdate.mockReset();
  mocks.forwardDelete.mockReset();
  mocks.forwardStart.mockReset().mockResolvedValue(outcome(makeForward()));
  mocks.forwardStop.mockReset().mockResolvedValue(outcome(makeForward()));
  mocks.forwardTrafficHistory.mockReset().mockResolvedValue({
    items: [],
    retention: {
      max_rows: 50_000,
      max_age_hours: 168,
      sample_interval_s: 10,
    },
    truncated: false,
  } satisfies ForwardTrafficHistory);
  mocks.copyText.mockReset().mockResolvedValue(true);
  mocks.state = baseState();
});

afterEach(cleanup);

describe("ForwardPage", () => {
  it("creates and starts a forward from the simple form with an auto-suggested local port", async () => {
    const user = userEvent.setup();
    const nodes = [
      makeNode(),
      makeNode({
        node_id: "node_2",
        node_name: "beta",
        virtual_ip: "10.88.0.3",
        online: false,
      }),
    ];
    const createdService = makeService({
      id: "svc_new",
      name: "beta-22",
      node_id: "node_2",
      remote_virtual_ip: "10.88.0.3",
      remote_port: 22,
    });
    const createdForward = makeForward({
      id: "fwd_new",
      name: "beta-22",
      service_id: "svc_new",
      node_id: "node_2",
      remote_virtual_ip: "10.88.0.3",
      remote_port: 22,
      local_port: 2222,
      status: "starting",
    });
    mocks.state = baseState({
      networkStatus: makeStatus({
        nodes: nodes as NetworkStatus["nodes"],
      }),
    });
    mocks.serviceCreate.mockResolvedValue(outcome(createdService));
    mocks.forwardCreate.mockResolvedValue(outcome(createdForward));
    mocks.forwardStart.mockResolvedValue(
      outcome({ ...createdForward, status: "active" }),
    );
    renderPage();

    expect(
      screen.getByText("选择目标并填写远程端口，本机端口会自动推荐，一步新建并启动。"),
    ).toBeInTheDocument();
    const targetSelect = screen.getByRole("combobox", {
      name: "目标节点",
    });
    expect(
      within(targetSelect).getByText("beta · 10.88.0.3 · 离线"),
    ).toBeInTheDocument();
    await user.selectOptions(targetSelect, "node_2");
    await user.click(screen.getByRole("button", { name: "SSH 22" }));

    expect(
      screen.getByRole("spinbutton", { name: "本机端口" }),
    ).toHaveValue(2222);
    expect(screen.getByText("127.0.0.1:2222")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "新建并启动" }));

    await waitFor(() =>
      expect(mocks.serviceCreate).toHaveBeenCalledWith(
        expect.objectContaining({
          network_id: "net_1",
          name: "beta-22",
          node_id: "node_2",
          protocol: "tcp",
          remote_virtual_ip: "10.88.0.3",
          remote_port: 22,
          target_binding: { mode: "virtual_ip" },
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    await waitFor(() =>
      expect(mocks.forwardCreate).toHaveBeenCalledWith(
        expect.objectContaining({
          name: "beta-22",
          service_id: "svc_new",
          bind_address: "127.0.0.1",
          local_port: 2222,
          allow_non_loopback: false,
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    await waitFor(() =>
      expect(mocks.forwardStart).toHaveBeenCalledWith(
        "fwd_new",
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    expect(mocks.state.refreshServices).toHaveBeenCalled();
    expect(mocks.state.refreshForwards).toHaveBeenCalled();
    expect(mocks.state.refreshNetwork).toHaveBeenCalled();
    expect(mocks.state.showToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "内网穿透已新建并启动" }),
    );
  });

  it("reuses a matching service instead of creating a duplicate", async () => {
    const user = userEvent.setup();
    mocks.state = baseState({
      services: [makeService()],
    });
    mocks.forwardCreate.mockResolvedValue(
      outcome(makeForward({ id: "fwd_reused", name: "alpha-8080" })),
    );
    renderPage();

    await user.click(screen.getByRole("button", { name: "新建并启动" }));

    await waitFor(() =>
      expect(mocks.forwardCreate).toHaveBeenCalledWith(
        expect.objectContaining({
          service_id: "svc_1",
          local_port: 8080,
        }),
        expect.any(Object),
      ),
    );
    expect(mocks.serviceCreate).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(mocks.forwardStart).toHaveBeenCalledWith(
        "fwd_reused",
        expect.any(Object),
      ),
    );
  });

  it("shows path and traffic, and supports stop, start and copy address", async () => {
    const user = userEvent.setup();
    const active = makeForward();
    const stopped = makeForward({
      id: "fwd_2",
      name: "db",
      local_port: 5432,
      remote_port: 5432,
      status: "stopped",
      peer_path: null,
      stats: {
        ...makeForward().stats,
        connections_active: 0,
        bytes_sent: 0,
        bytes_received: 0,
      },
    });
    mocks.state = baseState({
      services: [
        makeService(),
        makeService({
          id: "svc_2",
          name: "alpha-5432",
          remote_port: 5432,
        }),
      ],
      forwards: [active, stopped],
    });
    renderPage();

    const list = screen
      .getByRole("heading", { name: "内网穿透规则" })
      .closest("section");
    expect(list).not.toBeNull();
    const listQueries = within(list as HTMLElement);
    expect(listQueries.getByText("直连")).toBeInTheDocument();
    expect(
      listQueries.getByText("活动连接 2 · ↑ 1.00 KB · ↓ 2.00 KB"),
    ).toBeInTheDocument();
    expect(listQueries.getByText("10.88.0.2:8080")).toBeInTheDocument();
    expect(listQueries.getByText("127.0.0.1:8080")).toBeInTheDocument();

    await user.click(listQueries.getByRole("button", { name: "停止" }));
    await waitFor(() =>
      expect(mocks.forwardStop).toHaveBeenCalledWith(
        "fwd_1",
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    await user.click(listQueries.getByRole("button", { name: "启动" }));
    await waitFor(() =>
      expect(mocks.forwardStart).toHaveBeenCalledWith(
        "fwd_2",
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    await user.click(
      listQueries.getAllByRole("button", { name: "复制本机地址" })[0],
    );
    await waitFor(() =>
      expect(mocks.copyText).toHaveBeenCalledWith("127.0.0.1:8080"),
    );
    expect(mocks.state.showToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "已复制本机地址" }),
    );
  });

  it("guides from the empty state to the create form", async () => {
    const user = userEvent.setup();
    renderPage();

    const list = screen
      .getByRole("heading", { name: "内网穿透规则" })
      .closest("section");
    expect(list).not.toBeNull();
    const listQueries = within(list as HTMLElement);
    expect(listQueries.getByText("暂未创建内网穿透")).toBeInTheDocument();
    await user.click(
      listQueries.getByRole("button", { name: "新建第一个内网穿透" }),
    );
    expect(
      screen.getByRole("combobox", { name: "目标节点" }),
    ).toHaveFocus();
  });

  it("keeps advanced management capabilities collapsed by default", async () => {
    const user = userEvent.setup();
    const proxy: ServiceProxyStatus = {
      network_id: "net_1",
      node_id: "node_1",
      protocol: "tcp",
      bind_address: "10.88.0.2",
      virtual_port: 8080,
      loopback_port: 8080,
      state: "listening",
      connections_active: 1,
      connections_total: 2,
      connections_rejected: 0,
      bytes_sent: 512,
      bytes_received: 1024,
      datagrams_sent: 0,
      datagrams_received: 0,
      updated_at: "2026-12-29T00:00:00Z",
    };
    mocks.state = baseState({
      services: [makeService()],
      forwards: [makeForward({ peer_path: "relayed" })],
      serviceProxies: { "node_1:tcp:8080": proxy },
      eventFeed: [
        {
          seq: 4,
          id: "evt_1",
          ts: "2026-12-29T00:00:00Z",
          topic: "forward.state",
          payload: {
            previous: "starting",
            status: "active",
            forward_id: "fwd_1",
          },
        },
      ],
    });
    renderPage();

    const summary = screen.getByText("高级");
    const details = summary.closest("details");
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
    expect(within(details as HTMLElement).getByText("新建服务")).toBeInTheDocument();

    await user.click(summary);
    expect(details?.open).toBe(true);

    await user.click(
      within(details as HTMLElement).getByRole("button", {
        name: "新建服务",
      }),
    );
    expect(screen.getByText("目标绑定")).toBeInTheDocument();
    expect(screen.getByText("目标策略")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "目标 127.0.0.1 代理" }),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "取消" }));

    await user.click(
      within(details as HTMLElement).getByRole("tab", { name: /内网穿透详情/ }),
    );
    const advancedCreate = within(details as HTMLElement).getByRole("button", {
      name: "高级新建内网穿透",
    });
    expect(advancedCreate).toBeInTheDocument();
    await user.click(advancedCreate);
    expect(screen.getByText("最大并发连接 / UDP 会话")).toBeInTheDocument();
    expect(screen.getByText("本机监听地址")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "取消" }));

    await user.click(
      within(details as HTMLElement).getByRole("tab", { name: /流量历史/ }),
    );
    await waitFor(() =>
      expect(mocks.forwardTrafficHistory).toHaveBeenCalledWith({ limit: 120 }),
    );
    expect(
      within(details as HTMLElement).getByText("暂无流量历史"),
    ).toBeInTheDocument();

    await user.click(
      within(details as HTMLElement).getByRole("tab", { name: /目标代理/ }),
    );
    expect(within(details as HTMLElement).getByText("TCP:8080")).toBeInTheDocument();

    await user.click(
      within(details as HTMLElement).getByRole("tab", { name: /事件与审计/ }),
    );
    expect(
      within(details as HTMLElement).getByText("forward.state"),
    ).toBeInTheDocument();
    await user.click(
      within(details as HTMLElement).getByRole("button", {
        name: "查看审计记录",
      }),
    );
    expect(mocks.state.navigate).toHaveBeenCalledWith("settings", "audit");
  });

  it("preselects a node from intent and shows connection parameters without server endpoints", async () => {
    const clearIntent = vi.fn();
    const nodeA = makeNode();
    const nodeB = makeNode({
      node_id: "node_2",
      node_name: "beta",
      virtual_ip: "10.88.0.3",
    });
    const status = makeStatus({
      server: {
        coordination_url: "quic://coord.secret.example:7443",
        relay_url: "quic://relay.secret.example:7444",
      },
      nodes: [nodeA as NetworkStatus["nodes"][number], nodeB as NetworkStatus["nodes"][number]],
      peers: [
        {
          network_id: "net_1",
          node_id: "node_2",
          virtual_ip: "10.88.0.3",
          online: true,
          path: "relayed",
          candidate_addrs: [],
          metrics: {},
          updated_at: "2026-12-29T00:00:00Z",
        },
      ],
    });
    mocks.state = baseState({
      networkStatus: status,
      intent: "forward:node:node_2",
      clearIntent,
      forwards: [
        makeForward({
          node_id: "node_2",
          local_port: 18080,
          peer_path: "relayed",
        }),
      ],
    });
    renderPage();

    await waitFor(() => expect(clearIntent).toHaveBeenCalled());
    expect(screen.getByRole("combobox", { name: "目标节点" })).toHaveValue(
      "node_2",
    );

    const params = screen.getByRole("region", { name: "连接参数" });
    const paramsQueries = within(params);
    expect(paramsQueries.getByText("beta")).toBeInTheDocument();
    expect(paramsQueries.getByText("node_2")).toBeInTheDocument();
    expect(paramsQueries.getByText("10.88.0.3")).toBeInTheDocument();
    expect(paramsQueries.getByText("127.0.0.1:18080")).toBeInTheDocument();
    expect(paramsQueries.getAllByText("中继").length).toBeGreaterThan(0);
    expect(paramsQueries.queryByText(/coord\.secret/)).not.toBeInTheDocument();
    expect(paramsQueries.queryByText(/relay\.secret/)).not.toBeInTheDocument();
  });
});
