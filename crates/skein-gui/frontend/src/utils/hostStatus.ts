import type { Operation, Session } from "../api/types";

export type HostStatusTone =
  | "success"
  | "warning"
  | "danger"
  | "info"
  | "neutral";

export interface HostStatusView {
  key: string;
  tone: HostStatusTone;
  pulse?: boolean;
}

export function latestHostTestOperation(
  hostId: string,
  operations: Operation[],
): Operation | null {
  const matching = operations.filter(
    (operation) =>
      operation.kind === "host.test_connection" &&
      operation.resource_id === hostId,
  );
  matching.sort(
    (left, right) =>
      right.created_at.localeCompare(left.created_at) ||
      right.id.localeCompare(left.id),
  );
  return matching[0] ?? null;
}

/**
 * 主机卡片状态优先级：
 * 已连接会话 > 最新连通性测试（排队/运行/成功/失败） > 未测试。
 */
export function hostConnectionStatus(
  hostId: string,
  sessions: Session[],
  operations: Operation[],
): HostStatusView {
  const connected = sessions.some(
    (session) => session.host_id === hostId && session.status === "connected",
  );
  if (connected) {
    return { key: "hosts.statusConnected", tone: "success" };
  }

  const latest = latestHostTestOperation(hostId, operations);
  if (!latest) {
    return { key: "hosts.statusUntested", tone: "neutral" };
  }
  if (latest.status === "queued" || latest.status === "running") {
    return { key: "hosts.statusTesting", tone: "warning", pulse: true };
  }
  if (latest.status === "succeeded") {
    const result =
      latest.result && typeof latest.result === "object"
        ? (latest.result as Record<string, unknown>)
        : null;
    if (result?.reachable === false) {
      return { key: "hosts.statusUnreachable", tone: "danger" };
    }
    if (result?.authenticated === false) {
      return { key: "hosts.statusAuthFailed", tone: "danger" };
    }
    return { key: "hosts.statusAvailable", tone: "success" };
  }
  return { key: "hosts.statusUnreachable", tone: "danger" };
}
