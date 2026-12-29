export type ViewId =
  | "overview"
  | "hosts"
  | "network"
  | "forward"
  | "remote"
  | "settings";

export type HostsSection = "list" | "sessions" | "files";

export type SettingsSection =
  | "settings"
  | "credentials"
  | "operations"
  | "updates"
  | "diagnostics";

export const PRIMARY_VIEWS: ViewId[] = [
  "overview",
  "hosts",
  "network",
  "forward",
  "remote",
  "settings",
];

export const WORKSPACE_VIEWS: ViewId[] = [
  "overview",
  "hosts",
  "network",
  "forward",
  "remote",
];

export const SYSTEM_VIEWS: ViewId[] = ["settings"];

export interface AppLocation {
  view: ViewId;
  hostsSection: HostsSection;
  settingsSection: SettingsSection;
}

export interface SectionState {
  hostsSection: HostsSection;
  settingsSection: SettingsSection;
}

const DEFAULT_SECTIONS: SectionState = {
  hostsSection: "list",
  settingsSection: "settings",
};

/**
 * 将 localStorage 中的视图标识还原为一级入口 + 二级子页，
 * 同时兼容重构前保存的 sessions/files/operations/credentials 旧值。
 * SSH 页面已合并为单一工作区（左主机列表、右终端与折叠文件浏览），
 * 旧 sessions/files 值统一回到 hosts；无存储或未知值默认进入 hosts。
 */
export function resolveStoredLocation(stored: string | null): AppLocation {
  switch (stored) {
    case "sessions":
      return { view: "hosts", hostsSection: "list", settingsSection: "settings" };
    case "files":
      return { view: "hosts", hostsSection: "list", settingsSection: "settings" };
    case "operations":
      return { view: "settings", hostsSection: "list", settingsSection: "operations" };
    case "credentials":
      return { view: "settings", hostsSection: "list", settingsSection: "credentials" };
    case "hosts":
      return { view: "hosts", hostsSection: "list", settingsSection: "settings" };
    case "network":
      return { view: "network", hostsSection: "list", settingsSection: "settings" };
    case "forward":
      return { view: "forward", hostsSection: "list", settingsSection: "settings" };
    case "remote":
      return { view: "remote", hostsSection: "list", settingsSection: "settings" };
    case "settings":
      return { view: "settings", hostsSection: "list", settingsSection: "settings" };
    case "overview":
      return { view: "overview", hostsSection: "list", settingsSection: "settings" };
    default:
      return { view: "hosts", hostsSection: "list", settingsSection: "settings" };
  }
}

/**
 * 根据目标一级视图与可选深链 intent 计算二级子页。
 * 无 intent 时回到该视图的主子页；深链 intent 仍原样交给子页消费。
 */
export function resolveNavigation(
  view: ViewId,
  intent: string | null | undefined,
  current: SectionState = DEFAULT_SECTIONS,
): AppLocation {
  if (view === "hosts") {
    return {
      view,
      hostsSection: "list",
      settingsSection: current.settingsSection,
    };
  }

  if (view === "settings") {
    const keepHosts = { hostsSection: current.hostsSection };
    if (!intent) {
      return { view, ...keepHosts, settingsSection: "settings" };
    }
    if (intent === "credentials") {
      return { view, ...keepHosts, settingsSection: "credentials" };
    }
    if (intent === "operations" || intent === "events" || intent === "audit") {
      return { view, ...keepHosts, settingsSection: "operations" };
    }
    if (intent === "updates") {
      return { view, ...keepHosts, settingsSection: "updates" };
    }
    if (intent === "diagnostics") {
      return { view, ...keepHosts, settingsSection: "diagnostics" };
    }
    return { view, ...keepHosts, settingsSection: "settings" };
  }

  return {
    view,
    hostsSection: current.hostsSection,
    settingsSection: current.settingsSection,
  };
}

/** 将当前二级子页映射为兼容旧版的 skein.view 存储值。 */
export function locationStorageValue(location: AppLocation): string {
  if (location.view === "settings" && location.settingsSection === "operations") {
    return "operations";
  }
  if (location.view === "settings" && location.settingsSection === "credentials") {
    return "credentials";
  }
  return location.view;
}

export function isPrimaryView(value: string | null): value is ViewId {
  return value !== null && (PRIMARY_VIEWS as string[]).includes(value);
}
