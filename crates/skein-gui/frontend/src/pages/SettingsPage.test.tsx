import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Diagnosis, SettingItem, VersionInfo } from "../api/types";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../state/theme";
import { SettingsPage } from "./SettingsPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("./CredentialsPage", () => ({
  CredentialsPage: () => <div>credentials-page-stub</div>,
}));

vi.mock("./OperationsPage", () => ({
  OperationsPage: () => <div>operations-page-stub</div>,
}));

vi.mock("./UpdatesPanel", () => ({
  UpdatesPanel: () => <div>updates-page-stub</div>,
}));

function makeDiagnosis(): Diagnosis {
  return {
    generated_at: "2026-12-29T00:00:00Z",
    product: "Skein",
    version: "0.1.0",
    api_version: "1",
    ipc_protocol_min: 1,
    ipc_protocol_max: 1,
    agent_protocol_min: 1,
    agent_protocol_max: 1,
    daemon: {
      pid: 4242,
      uptime_s: 120,
      active_connections: 1,
      running_operations: 0,
      endpoint: "pipe",
    },
    database: {
      path: "/tmp/skein/skein.db",
      ok: true,
      schema_version: 10,
      journal_mode: "wal",
      foreign_keys: true,
      size_bytes: 65_536,
      hosts: 2,
      groups: 1,
      credentials: 1,
      operations_total: 3,
      operations_running: 0,
      events_total: 10,
      audit_total: 4,
      idempotency_records: 0,
    },
    vault: {
      backend: "encrypted_file",
      available: true,
      description: "Encrypted local vault",
    },
    events: {
      latest_seq: 10,
      retained_count: 10,
      retention_max_rows: 10_000,
      retention_max_age_hours: 168,
      subscribers: 1,
    },
    capabilities: ["forward"],
    log_summary: {
      captured_entries: 2,
      error_count: 0,
      warn_count: 1,
      recent: [
        {
          ts: "2026-12-29T00:00:00Z",
          level: "info",
          target: "skein_daemon",
          message: "started",
        },
      ],
    },
  };
}

function makeVersionInfo(): VersionInfo {
  return {
    product: "Skein",
    version: "0.1.0",
    api_version: "1",
    ipc_protocol_min: 1,
    ipc_protocol_max: 1,
    agent_protocol_min: 1,
    agent_protocol_max: 1,
    methods: ["health"],
    features: ["forward"],
  };
}

function makeSettings(): SettingItem[] {
  return [
    {
      key: "transfer.chunk_size_bytes",
      value: 65_536,
      default_value: 65_536,
      is_default: true,
      sensitive: false,
      description: "chunk size",
      updated_at: null,
    },
    {
      key: "events.retention_max_rows",
      value: 10_000,
      default_value: 10_000,
      is_default: true,
      sensitive: false,
      description: "retention",
      updated_at: null,
    },
  ];
}

function baseState(overrides: Record<string, unknown> = {}) {
  return {
    settings: makeSettings(),
    diagnosis: makeDiagnosis(),
    versionInfo: makeVersionInfo(),
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "/tmp/skein",
      reconnect_attempts: 0,
      last_event_seq: 10,
      last_connected_at: "2026-12-29T00:00:00Z",
    },
    daemonControl: {
      running: true,
      service_installed: true,
      service_active: true,
      launch_mode: "service",
      binary_path: "/usr/bin/skein-daemon",
      autostart_enabled: true,
      autostart_supported: true,
      data_dir: "/tmp/skein",
      endpoint: "pipe",
      message: null,
    },
    daemonControlLoading: false,
    daemonStarting: false,
    autostartBusy: false,
    credentials: [],
    operations: [],
    settingsSection: "settings",
    setSettingsSection: vi.fn(),
    intent: null,
    clearIntent: vi.fn(),
    refreshSettings: vi.fn().mockResolvedValue(undefined),
    refreshDiagnosis: vi.fn().mockResolvedValue(undefined),
    refreshVersion: vi.fn().mockResolvedValue(undefined),
    refreshDaemonControl: vi.fn().mockResolvedValue(undefined),
    startDaemon: vi.fn().mockResolvedValue(undefined),
    setAutostart: vi.fn().mockResolvedValue(undefined),
    upsertSetting: vi.fn(),
    showToast: vi.fn(),
    ...overrides,
  };
}

function renderPage() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <SettingsPage />
      </I18nProvider>
    </ThemeProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  window.localStorage.setItem("skein.theme", "system");
  mocks.state = baseState();
});

afterEach(cleanup);

describe("SettingsPage", () => {
  it("shows common settings by default and groups maintenance under one entry", async () => {
    const user = userEvent.setup();
    renderPage();

    expect(
      screen.getByRole("heading", { name: "外观主题" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "界面语言" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "桌面生命周期" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "高级 / 安全与维护" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("tablist")).not.toBeInTheDocument();

    const advancedSummary = screen.getByText("底层参数（2）");
    const advancedDetails = advancedSummary.closest("details");
    expect(advancedDetails).not.toBeNull();
    expect(advancedDetails?.open).toBe(false);
    expect(
      within(advancedDetails as HTMLElement).getByText(
        "transfer.chunk_size_bytes",
      ),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /凭据保险库/ }));
    expect(mocks.state.setSettingsSection).toHaveBeenCalledWith("credentials");
    await user.click(screen.getByRole("button", { name: /操作中心/ }));
    expect(mocks.state.setSettingsSection).toHaveBeenCalledWith("operations");
    await user.click(screen.getByRole("button", { name: /软件更新/ }));
    expect(mocks.state.setSettingsSection).toHaveBeenCalledWith("updates");
    await user.click(screen.getByRole("button", { name: /诊断与版本/ }));
    expect(mocks.state.setSettingsSection).toHaveBeenCalledWith("diagnostics");

    await user.click(screen.getByRole("button", { name: "深色" }));
    await waitFor(() =>
      expect(document.documentElement.dataset.theme).toBe("dark"),
    );
    expect(window.localStorage.getItem("skein.theme")).toBe("dark");

    await user.click(screen.getByRole("button", { name: "English" }));
    await waitFor(() =>
      expect(
        screen.getByRole("heading", { name: "Settings" }),
      ).toBeInTheDocument(),
    );
    expect(window.localStorage.getItem("skein.language")).toBe("en");
  });

  it("keeps technical diagnostics collapsed under detail and provides a back button", async () => {
    const user = userEvent.setup();
    mocks.state = baseState({ settingsSection: "diagnostics" });
    renderPage();

    expect(
      screen.getByRole("heading", { name: "诊断与版本" }),
    ).toBeInTheDocument();
    const summaryCard = screen
      .getByRole("heading", { name: "运行概况" })
      .closest("section");
    expect(summaryCard).not.toBeNull();
    expect(within(summaryCard as HTMLElement).getByText("v0.1.0")).toBeInTheDocument();

    const detailSummary = screen.getByText("诊断详情");
    const details = detailSummary.closest("details");
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
    const detailQueries = within(details as HTMLElement);
    expect(detailQueries.getByText("API 版本")).toBeInTheDocument();
    expect(detailQueries.getByText("IPC 协议范围")).toBeInTheDocument();
    const methodSummary = detailQueries.getByText(
      (_, element) =>
        element?.tagName === "SUMMARY" &&
        element.children.length === 0 &&
        element.textContent?.includes("RPC 方法") === true,
    );
    expect(methodSummary.textContent).toContain("能力集");

    await user.click(detailSummary);
    expect(details?.open).toBe(true);

    await user.click(screen.getByRole("button", { name: "返回设置" }));
    expect(mocks.state.setSettingsSection).toHaveBeenCalledWith("settings");
  });

  it("keeps credential, operations and update subpages reachable with a back action", () => {
    for (const [section, stub] of [
      ["credentials", "credentials-page-stub"],
      ["operations", "operations-page-stub"],
      ["updates", "updates-page-stub"],
    ] as const) {
      mocks.state = baseState({ settingsSection: section });
      const { unmount } = renderPage();
      expect(screen.getByText(stub)).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "返回设置" }),
      ).toBeInTheDocument();
      unmount();
    }
  });
});
