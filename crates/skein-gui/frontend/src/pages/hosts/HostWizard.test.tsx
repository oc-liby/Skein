import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Host } from "../../api/types";
import { I18nProvider } from "../../i18n";
import { HostWizard } from "./HostWizard";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  credentialImport: vi.fn(),
  credentialDelete: vi.fn(),
  hostCreate: vi.fn(),
  hostUpdate: vi.fn(),
  hostTestConnection: vi.fn(),
}));

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    credentialImport: mocks.credentialImport,
    credentialDelete: mocks.credentialDelete,
    hostCreate: mocks.hostCreate,
    hostUpdate: mocks.hostUpdate,
    hostTestConnection: mocks.hostTestConnection,
    sessionOpen: vi.fn(),
  },
}));

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.credentialImport.mockReset();
  mocks.credentialDelete.mockReset().mockResolvedValue({ id: "", deleted: true });
  mocks.hostCreate.mockReset();
  mocks.hostUpdate.mockReset();
  mocks.hostTestConnection.mockReset();
  mocks.state = {
    operations: [],
    upsertHost: vi.fn(),
    upsertOperation: vi.fn(),
    waitForOperation: vi.fn().mockResolvedValue(null),
    refreshCredentials: vi.fn().mockResolvedValue(undefined),
    openHostSession: vi.fn().mockResolvedValue(true),
    showToast: vi.fn(),
  };
});

afterEach(cleanup);

function renderWizard() {
  return render(
    <I18nProvider>
      <HostWizard
        groups={[]}
        credentials={[]}
        allHosts={[]}
        onClose={vi.fn()}
        onSaved={vi.fn()}
      />
    </I18nProvider>,
  );
}

describe("HostWizard", () => {
  it("splits a pasted user@host:port and walks through the three steps", async () => {
    const user = userEvent.setup();
    renderWizard();

    const target = screen.getByPlaceholderText("deploy@example.com:22");
    await user.type(target, "deploy@example.com:2222");

    expect(screen.getByDisplayValue("deploy")).toBeInTheDocument();
    expect(screen.getAllByDisplayValue("example.com")).toHaveLength(2);
    expect(screen.getByDisplayValue("2222")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "下一步" }));
    expect(screen.getByText("如何认证？")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "下一步" }));
    expect(screen.getByText("准备就绪")).toBeInTheDocument();
    expect(screen.getByText("deploy@example.com:2222")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "保存并打开终端" }),
    ).toBeInTheDocument();
  });

  it("blocks a malformed pasted address with an inline error", async () => {
    const user = userEvent.setup();
    renderWizard();

    const target = screen.getByPlaceholderText("deploy@example.com:22");
    await user.type(target, "deploy@example.com:70000");
    await user.click(screen.getByRole("button", { name: "下一步" }));

    expect(
      screen.getByText("地址格式无效，请检查用户名、主机与端口"),
    ).toBeInTheDocument();
    expect(screen.getByText("连接到哪台服务器？")).toBeInTheDocument();
  });

  it("enrolls a password, creates the host and opens the terminal", async () => {
    const user = userEvent.setup();
    const savedHost = {
      id: "host_1",
      name: "example.com",
      username: "deploy",
      hostname: "example.com",
      port: 2222,
      credential_ref: "cred_1",
      encoding: "utf-8",
      revision: 1,
    } as unknown as Host;
    mocks.credentialImport.mockResolvedValue({
      id: "cred_1",
      kind: "ssh_password",
      label: "example.com 密码",
      created_at: "2026-12-28T00:00:00Z",
      updated_at: "2026-12-28T00:00:00Z",
    });
    mocks.hostCreate.mockResolvedValue({ result: savedHost });
    const openHostSession = vi.fn().mockResolvedValue(true);
    mocks.state = {
      ...mocks.state,
      openHostSession,
    };
    renderWizard();

    await user.type(
      screen.getByPlaceholderText("deploy@example.com:22"),
      "deploy@example.com:2222",
    );
    await user.click(screen.getByRole("button", { name: "下一步" }));
    await user.click(screen.getByRole("radio", { name: "密码" }));
    await user.type(
      screen.getByPlaceholderText("输入 SSH 登录密码"),
      "s3cret",
    );
    await user.click(screen.getByRole("button", { name: "下一步" }));
    await user.click(
      screen.getByRole("button", { name: "保存并打开终端" }),
    );

    await waitFor(() =>
      expect(mocks.credentialImport).toHaveBeenCalledWith({
        kind: "ssh_password",
        label: "example.com 密码",
        secret: "s3cret",
      }),
    );
    expect(mocks.hostCreate).toHaveBeenCalledTimes(1);
    expect(mocks.hostCreate.mock.calls[0][0]).toMatchObject({
      name: "example.com",
      username: "deploy",
      hostname: "example.com",
      port: 2222,
      credential_ref: "cred_1",
    });
    await waitFor(() => expect(openHostSession).toHaveBeenCalledWith(savedHost));
  });
});
