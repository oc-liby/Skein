import type {
  EventEnvelope,
  Operation,
  Session,
  SettingItem,
  SftpProgress,
} from "../api/types";

export function upsertById<T extends { id: string }>(
  items: T[],
  next: T,
): T[] {
  const index = items.findIndex((item) => item.id === next.id);
  if (index < 0) {
    return [...items, next];
  }
  const copy = items.slice();
  copy[index] = next;
  return copy;
}

export function removeById<T extends { id: string }>(
  items: T[],
  id: string,
): T[] {
  return items.filter((item) => item.id !== id);
}

export function mergeEventFeed(
  current: EventEnvelope[],
  incoming: EventEnvelope[],
  limit = 500,
): EventEnvelope[] {
  const byId = new Map<string, EventEnvelope>();
  for (const event of current) byId.set(event.id, event);
  for (const event of incoming) {
    if (!event.ephemeral) byId.set(event.id, event);
  }
  return [...byId.values()]
    .sort((left, right) => left.seq - right.seq)
    .slice(-limit);
}

export function payloadObject(payload: unknown): Record<string, unknown> {
  if (typeof payload === "object" && payload !== null && !Array.isArray(payload)) {
    return payload as Record<string, unknown>;
  }
  return {};
}

export function extractOperation(event: EventEnvelope): Operation | null {
  const payload = payloadObject(event.payload);
  const candidate = payload.operation;
  if (
    typeof candidate === "object" &&
    candidate !== null &&
    typeof (candidate as { id?: unknown }).id === "string"
  ) {
    return candidate as Operation;
  }
  return null;
}

export function extractSession(event: EventEnvelope): Session | null {
  const payload = payloadObject(event.payload);
  const candidate = payload.session;
  if (
    typeof candidate === "object" &&
    candidate !== null &&
    typeof (candidate as { id?: unknown }).id === "string"
  ) {
    return candidate as Session;
  }
  return null;
}

export function extractSettingItem(event: EventEnvelope): SettingItem | null {
  const payload = payloadObject(event.payload);
  const candidate = payload.item;
  if (
    typeof candidate === "object" &&
    candidate !== null &&
    typeof (candidate as { key?: unknown }).key === "string"
  ) {
    return candidate as SettingItem;
  }
  return null;
}

export function extractSftpProgress(event: EventEnvelope): SftpProgress | null {
  const payload = payloadObject(event.payload);
  if (
    typeof payload.operation_id === "string" &&
    typeof payload.percent === "number"
  ) {
    return payload as unknown as SftpProgress;
  }
  return null;
}

export function describePayload(payload: unknown, max = 120): string {
  if (payload === null || payload === undefined) return "—";
  let text: string;
  try {
    text = JSON.stringify(payload);
  } catch {
    text = String(payload);
  }
  if (text.length <= max) return text;
  return `${text.slice(0, Math.max(1, max - 1))}…`;
}
