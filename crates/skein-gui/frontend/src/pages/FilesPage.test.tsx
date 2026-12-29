import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Host } from "../api/types";
import { I18nProvider } from "../i18n";
import { FilesPage } from "./FilesPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  sftpList: vi.fn(),
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../api/daemon", () => ({
  daemonApi: {
    sftpList: mocks.sftpList,
    sftpPut: vi.fn(),
    sftpGet: vi.fn(),
    operationWait: vi.fn(),
    operationCancel: vi.fn(),
    operationGet: vi.fn(),
  },
}));

const hostOne = {
  id: "host_1",
  name: "Prod",
  username: "deploy",
  hostname: "prod.example.com",
  port: 22,
  group: null,
  tags: [],
  revision: 1,
} as unknown as Host;

const hostTwo = {
  id: "host_2",
  name: "Stage",
  username: "deploy",
  hostname: "stage.example.com",
  port: 22,
  group: null,
  tags: [],
  revision: 1,
} as unknown as Host;

const rootEntries = [
  {
    name: "logs",
    path: "/srv/app/logs",
    type: "directory",
    size: null,
    permissions: 493,
    permissions_text: "drwxr-xr-x",
    mtime: "2026-12-30T00:00:00Z",
  },
  {
    name: "readme.txt",
    path: "/srv/app/readme.txt",
    type: "file",
    size: 128,
    permissions: 420,
    permissions_text: "-rw-r--r--",
    mtime: "2026-12-30T00:00:00Z",
  },
];

function baseStore(overrides: Record<string, unknown> = {}) {
  return {
    hosts: [hostOne, hostTwo],
    sessions: [],
    operations: [],
    sftpProgress: {},
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "data",
      reconnect_attempts: 0,
      last_event_seq: 0,
    },
    upsertOperation: vi.fn(),
    waitForOperation: vi.fn().mockResolvedValue(null),
    cancelOperation: vi.fn().mockResolvedValue(null),
    refreshOperations: vi.fn().mockResolvedValue(undefined),
    showToast: vi.fn(),
    ...overrides,
  };
}

function renderEmbedded(initialHostId?: string | null) {
  return render(
    <I18nProvider>
      <FilesPage embedded initialHostId={initialHostId} />
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.state = baseStore();
  mocks.sftpList.mockReset().mockImplementation(async (params) => {
    const requested = params.path === "." ? "/srv/app" : params.path;
    return {
      result: {
        path: requested,
        entries: requested === "/srv/app" ? rootEntries : [],
        total_entries:
          requested === "/srv/app" ? rootEntries.length : 0,
        returned_entries:
          requested === "/srv/app" ? rootEntries.length : 0,
        max_entries: 1000,
        truncated: false,
      },
    };
  });
});

afterEach(cleanup);

describe("FilesPage embedded", () => {
  it("loads the initial host and navigates into a remote directory", async () => {
    const user = userEvent.setup();
    const { container } = renderEmbedded(hostTwo.id);

    expect(container.firstChild).toHaveClass("files-page-embedded");
    expect(
      screen.queryByRole("heading", { name: "SFTP 文件传输" }),
    ).not.toBeInTheDocument();
    expect(await screen.findByText("远端目录")).toBeInTheDocument();
    expect(await screen.findByText("logs")).toBeInTheDocument();
    expect(screen.getByText("readme.txt")).toBeInTheDocument();
    expect(screen.getByText("共 2 项")).toBeInTheDocument();
    expect(screen.getByText("128 B")).toBeInTheDocument();
    const settingsToggle = screen.getByRole("button", {
      name: "传输设置",
    });
    expect(settingsToggle).toHaveAttribute("aria-expanded", "false");
    expect(
      container.querySelector("#directory-transfer-settings"),
    ).not.toBeInTheDocument();
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({ host_id: hostTwo.id, path: "." }),
      ),
    );

    await user.click(screen.getByRole("button", { name: "logs" }));
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({
          host_id: hostTwo.id,
          path: "/srv/app/logs",
        }),
      ),
    );
  });

  it("defaults to the first host and follows a target switch in transfer settings", async () => {
    const user = userEvent.setup();
    renderEmbedded();

    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({ host_id: hostOne.id }),
      ),
    );
    mocks.sftpList.mockClear();

    await user.click(screen.getByRole("button", { name: "传输设置" }));
    expect(
      screen.getByRole("button", { name: "传输设置" }),
    ).toHaveAttribute("aria-expanded", "true");
    const select = screen.getByRole("combobox", { name: "主机" });
    await user.selectOptions(select, hostTwo.id);
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({ host_id: hostTwo.id }),
      ),
    );
  });

  it("reuses a connected session from the folded transfer settings", async () => {
    const user = userEvent.setup();
    const connectedSession = {
      id: "sess_1",
      title: "Prod",
      hostname: "prod.example.com",
      port: 22,
      status: "connected",
    };
    mocks.state = baseStore({ sessions: [connectedSession] });
    renderEmbedded();

    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({ host_id: hostOne.id }),
      ),
    );
    mocks.sftpList.mockClear();

    await user.click(screen.getByRole("button", { name: "传输设置" }));
    await user.click(
      screen.getByRole("button", { name: "复用已打开会话" }),
    );
    await user.selectOptions(
      screen.getByRole("combobox", { name: "会话" }),
      connectedSession.id,
    );
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({ session_id: connectedSession.id }),
      ),
    );
  });

  it("keeps truncation and empty states visible below the directory toolbar", async () => {
    mocks.sftpList.mockResolvedValue({
      result: {
        path: "/srv/app",
        entries: rootEntries,
        total_entries: 1500,
        returned_entries: rootEntries.length,
        max_entries: 1000,
        truncated: true,
      },
    });
    const { unmount } = renderEmbedded(hostOne.id);

    expect(
      await screen.findByText(
        "条目超过上限，仅显示前 1000 项（共 1500 项）。",
      ),
    ).toBeInTheDocument();
    expect(screen.getByText("共 1500 项")).toBeInTheDocument();
    expect(screen.getByText("logs")).toBeInTheDocument();
    unmount();

    mocks.sftpList.mockResolvedValue({
      result: {
        path: "/srv/app",
        entries: [],
        total_entries: 0,
        returned_entries: 0,
        max_entries: 1000,
        truncated: false,
      },
    });
    renderEmbedded(hostOne.id);
    expect(await screen.findByText("目录为空")).toBeInTheDocument();
  });

  it("shows a no-target guide without requesting SFTP when no host exists", () => {
    mocks.state = baseStore({ hosts: [] });
    renderEmbedded();

    expect(
      screen.getByText("请选择主机或已连接会话以浏览远端目录。"),
    ).toBeInTheDocument();
    expect(mocks.sftpList).not.toHaveBeenCalled();
  });
});
