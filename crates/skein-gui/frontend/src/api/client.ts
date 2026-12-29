import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { RPC } from "./methods";
import type {
  AutostartStatus,
  BridgeStatus,
  DaemonLaunchStatus,
  DaemonStartResult,
  RpcOutcome,
  SkeinError,
  SkeinErrorCode,
  WslDistributionStatus,
  WslOverview,
  WslSyncOptions,
  WslSyncResult,
} from "./types";
import { downloadTextFile } from "../utils/format";

export const BRIDGE_EVENT_CONNECTION = "skein://connection";
export const BRIDGE_EVENT_LIVE = "skein://event";
export const BRIDGE_EVENT_RESYNC = "skein://resync";

export interface RpcCallOptions {
  dry_run?: boolean;
  idempotency_key?: string;
  timeout_ms?: number;
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

export function isTauriRuntime(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  const host = window as unknown as Record<string, unknown>;
  return (
    host.isTauri === true ||
    "__TAURI_INTERNALS__" in host ||
    "__TAURI__" in host
  );
}

export function normalizeSkeinError(error: unknown): SkeinError {
  if (isObject(error) && typeof error.code === "string") {
    return {
      code: error.code as SkeinErrorCode,
      message:
        typeof error.message === "string"
          ? error.message
          : "Skein daemon returned an error",
      retryable:
        typeof error.retryable === "boolean"
          ? error.retryable
          : error.code === "unavailable" ||
            error.code === "timeout" ||
            error.code === "rate_limited",
      details: error.details,
      request_id:
        typeof error.request_id === "string" ? error.request_id : undefined,
    };
  }
  if (error instanceof Error) {
    return {
      code: "internal",
      message: error.message,
      retryable: false,
    };
  }
  if (typeof error === "string") {
    return {
      code: "internal",
      message: error,
      retryable: false,
    };
  }
  return {
    code: "internal",
    message: "Unknown error",
    retryable: false,
  };
}

export function errorMessage(error: unknown): string {
  const normalized = normalizeSkeinError(error);
  return `[${normalized.code}] ${normalized.message}`;
}

export function isRetryableError(error: unknown): boolean {
  return normalizeSkeinError(error).retryable;
}

export async function invokeBridgeRpc<T>(
  method: string,
  params: unknown = {},
  options: RpcCallOptions = {},
): Promise<RpcOutcome<T>> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message:
        "Skein desktop bridge is unavailable. Run the Tauri desktop shell to connect to skein-daemon.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<RpcOutcome<T>>("bridge_rpc", {
      request: {
        method,
        params,
        dry_run: options.dry_run ?? false,
        idempotency_key: options.idempotency_key,
        timeout_ms: options.timeout_ms,
      },
    });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function getBridgeStatus(): Promise<import("./types").BridgeStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Skein desktop bridge is unavailable.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<import("./types").BridgeStatus>("bridge_status");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function requestBridgeReconnect(): Promise<import("./types").BridgeStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Skein desktop bridge is unavailable.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<import("./types").BridgeStatus>("bridge_reconnect");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function getDaemonControlStatus(): Promise<DaemonLaunchStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Skein desktop lifecycle controls are unavailable outside the desktop shell.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<DaemonLaunchStatus>("daemon_control_status");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function startDaemon(): Promise<DaemonStartResult> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Skein daemon can only be started from the desktop shell.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<DaemonStartResult>("daemon_start");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

function requireDesktopShell(action: string): SkeinError {
  return {
    code: "unavailable",
    message: `${action} is only available from the desktop shell.`,
    retryable: true,
  };
}

export async function getWslStatus(): Promise<WslOverview> {
  if (!isTauriRuntime()) {
    throw requireDesktopShell("WSL discovery");
  }
  try {
    return await invoke<WslOverview>("wsl_status");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function startWslClient(
  distribution: string,
): Promise<WslDistributionStatus> {
  if (!isTauriRuntime()) {
    throw requireDesktopShell("Starting a WSL client");
  }
  try {
    return await invoke<WslDistributionStatus>("wsl_start", { distribution });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function stopWslClient(
  distribution: string,
): Promise<WslDistributionStatus> {
  if (!isTauriRuntime()) {
    throw requireDesktopShell("Stopping a WSL client");
  }
  try {
    return await invoke<WslDistributionStatus>("wsl_stop", { distribution });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function connectWslClient(
  distribution: string,
): Promise<BridgeStatus> {
  if (!isTauriRuntime()) {
    throw requireDesktopShell("Connecting to a WSL client");
  }
  try {
    return await invoke<BridgeStatus>("wsl_connect", { distribution });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function disconnectToLocalDaemon(): Promise<BridgeStatus> {
  if (!isTauriRuntime()) {
    throw requireDesktopShell("Switching to the local daemon");
  }
  try {
    return await invoke<BridgeStatus>("wsl_disconnect");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function syncWslConfiguration(
  distribution: string,
  options: WslSyncOptions,
): Promise<WslSyncResult> {
  if (!isTauriRuntime()) {
    throw requireDesktopShell("WSL configuration sharing");
  }
  try {
    return await invoke<WslSyncResult>("wsl_sync", {
      distribution,
      options,
    });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function getAutostart(): Promise<AutostartStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Login autostart is only available from the desktop shell.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<AutostartStatus>("autostart_get");
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function setAutostart(enabled: boolean): Promise<AutostartStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Login autostart is only available from the desktop shell.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    return await invoke<AutostartStatus>("autostart_set", { enabled });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export async function listenBridgeEvent<T>(
  eventName: string,
  handler: (payload: T) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<T>(eventName, (event) => handler(event.payload));
}

export async function fetchHealth(): Promise<import("./types").Health> {
  return (await invokeBridgeRpc<import("./types").Health>(RPC.HEALTH)).result;
}

export async function saveTextFile(
  filename: string,
  contents: string,
  mime = "application/json;charset=utf-8",
): Promise<string> {
  if (isTauriRuntime()) {
    try {
      return await invoke<string>("save_export_file", {
        request: { file_name: filename, contents },
      });
    } catch (error) {
      throw normalizeSkeinError(error);
    }
  }
  downloadTextFile(filename, contents, mime);
  return filename;
}

export async function openInFolder(path: string): Promise<void> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Opening folders is only available in the desktop shell.",
      retryable: true,
    } satisfies SkeinError;
  }
  try {
    await invoke<void>("open_in_folder", { path });
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}
