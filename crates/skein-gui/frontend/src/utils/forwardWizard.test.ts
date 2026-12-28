import { describe, expect, it } from "vitest";
import type { ForwardView, ServiceSpec } from "../api/types";
import {
  COMMON_SERVICE_PRESETS,
  emptyTargetPolicy,
  findReusableService,
  formatForwardLocalAddress,
  formatForwardTarget,
  localPortInUse,
  suggestLocalPort,
  uniqueName,
} from "./forwardWizard";

function makeService(overrides: Partial<ServiceSpec> = {}): ServiceSpec {
  return {
    id: "svc_1",
    network_id: "net_1",
    name: "web",
    node_id: "node_1",
    protocol: "tcp",
    remote_virtual_ip: "10.88.0.2",
    remote_port: 8080,
    policy: emptyTargetPolicy(),
    target_binding: { mode: "virtual_ip" },
    revision: 1,
    created_at: "2026-12-29T00:00:00Z",
    updated_at: "2026-12-29T00:00:00Z",
    ...overrides,
  };
}

function makeForward(overrides: Partial<ForwardView> = {}): ForwardView {
  return {
    id: "fwd_1",
    name: "web",
    network_id: "net_1",
    service_id: "svc_1",
    node_id: "node_1",
    protocol: "tcp",
    bind_address: "127.0.0.1",
    local_port: 8080,
    remote_virtual_ip: "10.88.0.2",
    remote_port: 8080,
    target_binding: { mode: "virtual_ip" },
    enabled: true,
    status: "active",
    max_connections: 128,
    idle_timeout_ms: 300_000,
    allow_non_loopback: false,
    revision: 1,
    created_at: "2026-12-29T00:00:00Z",
    updated_at: "2026-12-29T00:00:00Z",
    stats: {
      connections_active: 0,
      connections_total: 0,
      connections_rejected: 0,
      bytes_sent: 0,
      bytes_received: 0,
      datagrams_sent: 0,
      datagrams_received: 0,
      updated_at: "2026-12-29T00:00:00Z",
    },
    ...overrides,
  };
}

describe("forward wizard helpers", () => {
  it("offers common service presets and suggests free local ports", () => {
    expect(COMMON_SERVICE_PRESETS.map((item) => item.port)).toEqual([
      8080, 22, 3389,
    ]);
    expect(suggestLocalPort(8080, [])).toBe(8080);
    expect(suggestLocalPort(8080, [{ local_port: 8080 }])).toBe(8081);
    expect(suggestLocalPort(22, [])).toBe(2222);
    expect(
      suggestLocalPort(22, [{ local_port: 2222 }, { local_port: 2223 }]),
    ).toBe(2224);
    expect(suggestLocalPort(80, [])).toBe(8080);
    expect(localPortInUse(8080, [makeForward()])).toBe(true);
    expect(localPortInUse(8080, [makeForward()], "fwd_1")).toBe(false);
  });

  it("reuses only a service with the same virtual-IP target", () => {
    const ready = makeService();
    const target = {
      networkId: "net_1",
      nodeId: "node_1",
      protocol: "tcp" as const,
      remoteVirtualIp: "10.88.0.2",
      remotePort: 8080,
    };
    expect(findReusableService([ready], target)).toBe(ready);
    expect(
      findReusableService([ready], { ...target, remotePort: 22 }),
    ).toBeNull();
    expect(
      findReusableService(
        [makeService({ target_binding: { mode: "loopback_proxy", loopback_port: 8080 } })],
        target,
      ),
    ).toBeNull();
    expect(
      findReusableService([makeService({ protocol: "udp" })], target),
    ).toBeNull();
  });

  it("creates unique names and formats local/target addresses", () => {
    expect(uniqueName("node-8080", [])).toBe("node-8080");
    expect(uniqueName("node-8080", ["node-8080"])).toBe("node-8080-2");
    expect(uniqueName("node-8080", ["node-8080", "node-8080-2"])).toBe(
      "node-8080-3",
    );
    expect(formatForwardLocalAddress(makeForward())).toBe("127.0.0.1:8080");
    expect(formatForwardTarget(makeForward())).toBe("10.88.0.2:8080");
  });
});
