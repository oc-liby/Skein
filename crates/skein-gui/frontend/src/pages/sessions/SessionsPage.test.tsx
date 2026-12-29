import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Session } from "../../api/types";
import { I18nProvider } from "../../i18n";
import { ThemeProvider } from "../../state/theme";
import { SessionsPage } from "./SessionsPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
}));

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("./TerminalView", () => ({
  TerminalView: ({ session }: { session: Session }) => (
    <div data-testid={`terminal-${session.id}`}>{session.id}</div>
  ),
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    sessionOpen: vi.fn(),
    sessionClose: vi.fn(),
    sessionResize: vi.fn(),
    sessionRead: vi.fn(),
  },
}));

function makeSession(id: string, title: string): Session {
  return {
    id,
    kind: "ssh",
    host_id: `host_${id}`,
    host_name: title,
    hostname: `${title.toLowerCase()}.example.com`,
    port: 22,
    username: "deploy",
    title,
    status: "connected",
    encoding: "utf-8",
    term: "xterm-256color",
    cols: 120,
    rows: 32,
    output_buffer_bytes: 0,
    output_start_offset: 0,
    output_end_offset: 0,
    output_buffered_bytes: 0,
    output_dropped_bytes: 0,
    output_seq: 0,
    reconnect_attempts: 0,
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T00:00:00Z",
  } as Session;
}

const prodSession = makeSession("sess_1", "Prod");
const prodSessionSecond = {
  ...prodSession,
  id: "sess_3",
  created_at: "2026-12-30T00:01:00Z",
  updated_at: "2026-12-30T00:01:00Z",
} as Session;
const stageSession = makeSession("sess_2", "Stage");

function baseStore(overrides: Record<string, unknown> = {}) {
  return {
    sessions: [] as Session[],
    sessionsBootstrapping: false,
    activeSessionId: null as string | null,
    selectSession: vi.fn(),
    hosts: [],
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "data",
      reconnect_attempts: 0,
      last_event_seq: 0,
    },
    intent: null,
    clearIntent: vi.fn(),
    refreshSessions: vi.fn().mockResolvedValue(undefined),
    upsertSession: vi.fn(),
    removeSession: vi.fn(),
    showToast: vi.fn(),
    navigate: vi.fn(),
    ...overrides,
  };
}

function renderPage() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <SessionsPage active embedded />
      </I18nProvider>
    </ThemeProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.state = baseStore();
});

afterEach(cleanup);

describe("SessionsPage", () => {
  it("renders embedded session tabs and switches the active session", async () => {
    const user = userEvent.setup();
    mocks.state = baseStore({
      sessions: [prodSession, stageSession],
      activeSessionId: prodSession.id,
    });
    const { container } = renderPage();

    expect(container.firstChild).toHaveClass("ssh-terminal-pane");
    const tabs = screen.getByRole("tablist", { name: "会话标签" });
    expect(
      within(tabs).getByRole("tab", { name: /Prod/ }),
    ).toHaveAttribute("aria-selected", "true");
    expect(
      within(tabs).getByRole("tab", { name: /Stage/ }),
    ).toHaveAttribute("aria-selected", "false");

    await user.click(within(tabs).getByRole("tab", { name: /Stage/ }));
    expect(mocks.state.selectSession).toHaveBeenCalledWith(stageSession.id);
  });

  it("keeps multiple sessions for the same host as independent switchable tabs", async () => {
    const user = userEvent.setup();
    mocks.state = baseStore({
      sessions: [prodSession, prodSessionSecond],
      activeSessionId: prodSession.id,
    });
    renderPage();

    const tabs = screen.getByRole("tablist", { name: "会话标签" });
    const prodTabs = within(tabs).getAllByRole("tab", { name: /Prod/ });
    expect(prodTabs).toHaveLength(2);
    expect(prodTabs[0]).toHaveAttribute("aria-selected", "true");
    expect(prodTabs[1]).toHaveAttribute("aria-selected", "false");
    expect(
      screen.getByTestId(`terminal-${prodSession.id}`),
    ).toBeInTheDocument();
    expect(
      screen.getByTestId(`terminal-${prodSessionSecond.id}`),
    ).toBeInTheDocument();

    await user.click(prodTabs[1]);
    expect(mocks.state.selectSession).toHaveBeenCalledWith(
      prodSessionSecond.id,
    );
  });

  it("shows an empty-state guide when no session is open", async () => {
    const user = userEvent.setup();
    renderPage();

    expect(screen.getByText("没有打开的会话")).toBeInTheDocument();
    expect(
      screen.getByText(/单击选中，双击或点「新建会话」打开终端/),
    ).toBeInTheDocument();
    const openButtons = screen.getAllByRole("button", { name: "打开会话" });
    expect(openButtons.length).toBeGreaterThan(0);

    await user.click(openButtons[openButtons.length - 1]);
    expect(
      await screen.findByRole("heading", { name: "打开会话" }),
    ).toBeInTheDocument();
  });

  it("shows the startup local-shell state instead of the empty guide", () => {
    mocks.state = baseStore({ sessionsBootstrapping: true });
    renderPage();

    expect(
      screen.getByRole("status", { name: "正在打开本机 shell…" }),
    ).toBeInTheDocument();
    expect(screen.getByText("正在打开本机 shell…")).toBeInTheDocument();
    expect(screen.queryByText("没有打开的会话")).not.toBeInTheDocument();
  });
});
