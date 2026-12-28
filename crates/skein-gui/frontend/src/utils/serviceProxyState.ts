import type {
  EventEnvelope,
  ForwardProtocol,
  LoopbackProxyState,
  ServiceProxyStatus,
  SkeinError,
} from "../api/types";
import { formatBytes } from "./format";

type UnknownRecord = Record<string, unknown>;

function asRecord(value: unknown): UnknownRecord | null {
  return typeof value === "object" && value !== null
    ? (value as UnknownRecord)
    : null;
}

function asNumber(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function parseError(value: unknown): SkeinError | null {
  const record = asRecord(value);
  if (!record || typeof record.code !== "string" || typeof record.message !== "string") {
    return null;
  }
  return {
    code: record.code as SkeinError["code"],
    message: record.message,
    retryable: record.retryable === true,
    details: record.details,
    request_id:
      typeof record.request_id === "string" ? record.request_id : undefined,
  };
}

function parseState(value: unknown): LoopbackProxyState | null {
  return value === "starting" ||
    value === "listening" ||
    value === "stopped" ||
    value === "failed"
    ? value
    : null;
}

function parseProtocol(value: unknown): ForwardProtocol | null {
  return value === "tcp" || value === "udp" ? value : null;
}

export function parseServiceProxyStatus(payload: unknown): ServiceProxyStatus | null {
  const event = asRecord(payload);
  if (!event) return null;
  const status = asRecord(event.status) ?? (event.state ? event : null);
  if (!status) return null;
  const protocol = parseProtocol(status.protocol);
  const state = parseState(status.state);
  if (
    !protocol ||
    !state ||
    typeof status.network_id !== "string" ||
    typeof status.node_id !== "string" ||
    typeof status.bind_address !== "string" ||
    typeof status.updated_at !== "string"
  ) {
    return null;
  }
  return {
    network_id: status.network_id,
    node_id: status.node_id,
    protocol,
    bind_address: status.bind_address,
    virtual_port: asNumber(status.virtual_port),
    loopback_port: asNumber(status.loopback_port),
    state,
    connections_active: asNumber(status.connections_active),
    connections_total: asNumber(status.connections_total),
    connections_rejected: asNumber(status.connections_rejected),
    bytes_sent: asNumber(status.bytes_sent),
    bytes_received: asNumber(status.bytes_received),
    datagrams_sent: asNumber(status.datagrams_sent),
    datagrams_received: asNumber(status.datagrams_received),
    last_error: parseError(status.last_error),
    updated_at: status.updated_at,
  };
}

export function parseServiceProxyStatusFromEvent(
  event: EventEnvelope,
): ServiceProxyStatus | null {
  return event.topic === "service.proxy.state"
    ? parseServiceProxyStatus(event.payload)
    : null;
}

export function serviceProxyKey(status: ServiceProxyStatus): string {
  return `${status.network_id}:${status.node_id}:${status.protocol}:${status.virtual_port}`;
}

export function mergeServiceProxyStatus(
  current: Record<string, ServiceProxyStatus>,
  incoming: ServiceProxyStatus,
): Record<string, ServiceProxyStatus> {
  const key = serviceProxyKey(incoming);
  const existing = current[key];
  if (existing) {
    const existingTime = Date.parse(existing.updated_at);
    const incomingTime = Date.parse(incoming.updated_at);
    if (
      Number.isFinite(existingTime) &&
      Number.isFinite(incomingTime) &&
      incomingTime < existingTime
    ) {
      return current;
    }
  }
  return { ...current, [key]: incoming };
}

export function mergeServiceProxySnapshot(
  current: Record<string, ServiceProxyStatus>,
  snapshot: ServiceProxyStatus[],
  snapshotUpdatedAt?: string,
): Record<string, ServiceProxyStatus> {
  const merged: Record<string, ServiceProxyStatus> = { ...current };
  const snapshotTime = snapshotUpdatedAt ? Date.parse(snapshotUpdatedAt) : Number.NaN;
  const snapshotKeys = new Set(snapshot.map(serviceProxyKey));

  if (Number.isFinite(snapshotTime)) {
    for (const [key, existing] of Object.entries(current)) {
      if (snapshotKeys.has(key)) continue;
      const existingTime = Date.parse(existing.updated_at);
      if (Number.isFinite(existingTime) && existingTime < snapshotTime) {
        delete merged[key];
      }
    }
  }

  return snapshot.reduce(
    (result, incoming) => mergeServiceProxyStatus(result, incoming),
    merged,
  );
}

export function sortServiceProxyStatuses(
  proxies: Record<string, ServiceProxyStatus>,
): ServiceProxyStatus[] {
  return Object.values(proxies).sort(
    (left, right) =>
      left.node_id.localeCompare(right.node_id) ||
      left.protocol.localeCompare(right.protocol) ||
      left.virtual_port - right.virtual_port,
  );
}

export function describeServiceProxyStatus(status: ServiceProxyStatus): string {
  const connections = `${status.connections_active}/${status.connections_total} conn · rejected ${status.connections_rejected}`;
  const traffic = `↑ ${formatBytes(status.bytes_sent)} · ↓ ${formatBytes(status.bytes_received)}`;
  const datagrams =
    status.protocol === "udp"
      ? ` · datagrams ${status.datagrams_sent}/${status.datagrams_received}`
      : "";
  const error = status.last_error
    ? ` · last_error: [${status.last_error.code}] ${status.last_error.message}`
    : "";
  return `${connections} · ${traffic}${datagrams}${error}`;
}

export function serviceProxyEventSummary(
  event: EventEnvelope,
): { label: string; detail: string } | null {
  const status = parseServiceProxyStatusFromEvent(event);
  if (!status) return null;
  return {
    label: `${status.protocol.toUpperCase()} ${status.bind_address} · ${status.state}`,
    detail: describeServiceProxyStatus(status),
  };
}
