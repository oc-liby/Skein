import { describe, expect, it } from "vitest";
import type { EventEnvelope, ServiceProxyStatus } from "../api/types";
import {
  describeServiceProxyStatus,
  mergeServiceProxyStatus,
  mergeServiceProxySnapshot,
  parseServiceProxyStatusFromEvent,
  serviceProxyEventSummary,
  serviceProxyKey,
  sortServiceProxyStatuses,
} from "./serviceProxyState";

function status(overrides: Partial<ServiceProxyStatus> = {}): ServiceProxyStatus {
  return {
    network_id: "net_00000000000000000000000000000001",
    node_id: "node_00000000000000000000000000000002",
    protocol: "tcp",
    bind_address: "10.88.0.2:8080",
    virtual_port: 8080,
    loopback_port: 3000,
    state: "listening",
    connections_active: 1,
    connections_total: 4,
    connections_rejected: 1,
    bytes_sent: 2048,
    bytes_received: 1024,
    datagrams_sent: 0,
    datagrams_received: 0,
    last_error: null,
    updated_at: "2026-12-26T00:00:00Z",
    ...overrides,
  };
}

function event(payload: unknown, topic = "service.proxy.state"): EventEnvelope {
  return {
    seq: 1,
    id: "evt_00000000000000000000000000000001",
    ts: "2026-12-26T00:00:00Z",
    topic,
    payload,
  };
}

describe("service.proxy.state parsing", () => {
  it("parses nested LoopbackProxyEvent payloads with error and counters", () => {
    const proxy = status({
      state: "failed",
      last_error: {
        code: "unavailable",
        message: "connect 127.0.0.1:3000 failed",
        retryable: true,
      },
    });
    const parsed = parseServiceProxyStatusFromEvent(
      event({ network_id: proxy.network_id, node_id: proxy.node_id, status: proxy }),
    );
    expect(parsed).toEqual(proxy);
    expect(describeServiceProxyStatus(parsed!)).toContain("rejected 1");
    expect(describeServiceProxyStatus(parsed!)).toContain("connect 127.0.0.1:3000 failed");
  });

  it("ignores other topics and malformed payloads", () => {
    expect(parseServiceProxyStatusFromEvent(event(status(), "service.created"))).toBeNull();
    expect(
      parseServiceProxyStatusFromEvent(event({ status: { state: "unknown" } })),
    ).toBeNull();
    expect(serviceProxyEventSummary(event({ status: { protocol: "tcp" } }))).toBeNull();
  });

  it("merges by proxy identity and ignores stale snapshots", () => {
    const first = status({ updated_at: "2026-12-26T00:00:02Z" });
    const merged = mergeServiceProxyStatus({}, first);
    const older = status({
      state: "failed",
      updated_at: "2026-12-26T00:00:01Z",
    });
    expect(mergeServiceProxyStatus(merged, older)).toBe(merged);
    const recovered = status({
      state: "listening",
      bytes_sent: 4096,
      updated_at: "2026-12-26T00:00:03Z",
    });
    const updated = mergeServiceProxyStatus(merged, recovered);
    expect(Object.values(updated)[0].state).toBe("listening");
    expect(Object.values(updated)[0].bytes_sent).toBe(4096);
  });

  it("sorts proxies deterministically and builds event summaries", () => {
    const udp = status({
      protocol: "udp",
      bind_address: "10.88.0.2:5353",
      virtual_port: 5353,
      datagrams_sent: 3,
      datagrams_received: 2,
      updated_at: "2026-12-26T00:00:03Z",
    });
    const tcp = status({ updated_at: "2026-12-26T00:00:03Z" });
    const sorted = sortServiceProxyStatuses({ b: udp, a: tcp });
    expect(sorted.map((item) => item.protocol)).toEqual(["tcp", "udp"]);

    const summary = serviceProxyEventSummary(
      event({ network_id: udp.network_id, node_id: udp.node_id, status: udp }),
    );
    expect(summary?.label).toBe("UDP 10.88.0.2:5353 · listening");
    expect(summary?.detail).toContain("datagrams 3/2");
    expect(summary?.detail).toContain("2.00 KB");
  });

  it("initializes from network.status and preserves newer live events", () => {
    const snapshotProxy = status({ updated_at: "2026-12-26T00:00:05Z" });
    const liveNewer = status({
      node_id: "node_00000000000000000000000000000003",
      state: "failed",
      updated_at: "2026-12-26T00:00:06Z",
    });
    const staleOnly = status({
      node_id: "node_00000000000000000000000000000004",
      updated_at: "2026-12-26T00:00:01Z",
    });
    const current = {
      [serviceProxyKey(snapshotProxy)]: status({
        state: "failed",
        updated_at: "2026-12-26T00:00:06Z",
      }),
      [serviceProxyKey(liveNewer)]: liveNewer,
      [serviceProxyKey(staleOnly)]: staleOnly,
    };

    const merged = mergeServiceProxySnapshot(
      current,
      [snapshotProxy],
      "2026-12-26T00:00:05Z",
    );
    expect(Object.values(merged)).toHaveLength(2);
    expect(merged[serviceProxyKey(snapshotProxy)].state).toBe("failed");
    expect(merged[serviceProxyKey(liveNewer)]).toEqual(liveNewer);
    expect(merged[serviceProxyKey(staleOnly)]).toBeUndefined();
  });
});
