import { describe, expect, it } from "vitest";
import type { Operation, Session } from "../api/types";
import { hostConnectionStatus, latestHostTestOperation } from "./hostStatus";

function testOperation(overrides: Partial<Operation> = {}): Operation {
  return {
    id: "op_1",
    kind: "host.test_connection",
    status: "succeeded",
    resource_id: "host_1",
    created_at: "2026-12-28T10:00:00Z",
    ...overrides,
  };
}

function session(status: Session["status"]): Session {
  return {
    host_id: "host_1",
    status,
  } as Session;
}

describe("hostConnectionStatus", () => {
  it("shows untested when there is no session or test operation", () => {
    expect(hostConnectionStatus("host_1", [], [])).toEqual({
      key: "hosts.statusUntested",
      tone: "neutral",
    });
  });

  it("prioritizes a connected session over test results", () => {
    const failed = testOperation({ status: "failed" });
    expect(
      hostConnectionStatus("host_1", [session("connected")], [failed]),
    ).toEqual({
      key: "hosts.statusConnected",
      tone: "success",
    });
  });

  it("maps running, succeeded and failed test operations", () => {
    expect(
      hostConnectionStatus("host_1", [], [
        testOperation({ status: "running" }),
      ]),
    ).toEqual({
      key: "hosts.statusTesting",
      tone: "warning",
      pulse: true,
    });
    expect(
      hostConnectionStatus("host_1", [], [
        testOperation({
          result: { reachable: true, authenticated: true },
        }),
      ]),
    ).toEqual({ key: "hosts.statusAvailable", tone: "success" });
    expect(
      hostConnectionStatus("host_1", [], [
        testOperation({ result: { reachable: false } }),
      ]),
    ).toEqual({ key: "hosts.statusUnreachable", tone: "danger" });
    expect(
      hostConnectionStatus("host_1", [], [
        testOperation({ result: { reachable: true, authenticated: false } }),
      ]),
    ).toEqual({ key: "hosts.statusAuthFailed", tone: "danger" });
    expect(
      hostConnectionStatus("host_1", [], [
        testOperation({ status: "failed" }),
      ]),
    ).toEqual({ key: "hosts.statusUnreachable", tone: "danger" });
  });

  it("uses the newest test operation for the status", () => {
    const older = testOperation({
      id: "op_old",
      status: "failed",
      created_at: "2026-12-28T09:00:00Z",
    });
    const newer = testOperation({
      id: "op_new",
      status: "succeeded",
      result: { reachable: true, authenticated: true },
      created_at: "2026-12-28T10:00:00Z",
    });
    expect(latestHostTestOperation("host_1", [older, newer])?.id).toBe(
      "op_new",
    );
    expect(hostConnectionStatus("host_1", [], [older, newer])).toEqual({
      key: "hosts.statusAvailable",
      tone: "success",
    });
  });
});
