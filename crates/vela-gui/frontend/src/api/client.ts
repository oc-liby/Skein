import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { RPC } from "./methods";
import type {
  AutostartStatus,
  DaemonLaunchStatus,
  DaemonStartResult,
  RpcOutcome,
  VelaError,
  VelaErrorCode,
} from "./types";
import { downloadTextFile } from "../utils/format";

export const BRIDGE_EVENT_CONNECTION = "vela://connection";
export const BRIDGE_EVENT_LIVE = "vela://event";
export const BRIDGE_EVENT_RESYNC = "vela://resync";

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

export function normalizeVelaError(error: unknown): VelaError {
  if (isObject(error) && typeof error.code === "string") {
    return {
      code: error.code as VelaErrorCode,
      message:
        typeof error.message === "string"
          ? error.message
          : "Vela daemon returned an error",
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
  const normalized = normalizeVelaError(error);
  return `[${normalized.code}] ${normalized.message}`;
}

export function isRetryableError(error: unknown): boolean {
  return normalizeVelaError(error).retryable;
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
        "Vela desktop bridge is unavailable. Run the Tauri desktop shell to connect to vela-daemon.",
      retryable: true,
    } satisfies VelaError;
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
    throw normalizeVelaError(error);
  }
}

export async function getBridgeStatus(): Promise<import("./types").BridgeStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Vela desktop bridge is unavailable.",
      retryable: true,
    } satisfies VelaError;
  }
  try {
    return await invoke<import("./types").BridgeStatus>("bridge_status");
  } catch (error) {
    throw normalizeVelaError(error);
  }
}

export async function requestBridgeReconnect(): Promise<import("./types").BridgeStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Vela desktop bridge is unavailable.",
      retryable: true,
    } satisfies VelaError;
  }
  try {
    return await invoke<import("./types").BridgeStatus>("bridge_reconnect");
  } catch (error) {
    throw normalizeVelaError(error);
  }
}

export async function getDaemonControlStatus(): Promise<DaemonLaunchStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Vela desktop lifecycle controls are unavailable outside the desktop shell.",
      retryable: true,
    } satisfies VelaError;
  }
  try {
    return await invoke<DaemonLaunchStatus>("daemon_control_status");
  } catch (error) {
    throw normalizeVelaError(error);
  }
}

export async function startDaemon(): Promise<DaemonStartResult> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Vela daemon can only be started from the desktop shell.",
      retryable: true,
    } satisfies VelaError;
  }
  try {
    return await invoke<DaemonStartResult>("daemon_start");
  } catch (error) {
    throw normalizeVelaError(error);
  }
}

export async function getAutostart(): Promise<AutostartStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Login autostart is only available from the desktop shell.",
      retryable: true,
    } satisfies VelaError;
  }
  try {
    return await invoke<AutostartStatus>("autostart_get");
  } catch (error) {
    throw normalizeVelaError(error);
  }
}

export async function setAutostart(enabled: boolean): Promise<AutostartStatus> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Login autostart is only available from the desktop shell.",
      retryable: true,
    } satisfies VelaError;
  }
  try {
    return await invoke<AutostartStatus>("autostart_set", { enabled });
  } catch (error) {
    throw normalizeVelaError(error);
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
      throw normalizeVelaError(error);
    }
  }
  downloadTextFile(filename, contents, mime);
  return filename;
}
