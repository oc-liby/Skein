import { describe, expect, it } from "vitest";
import type { NetworkStatus } from "../api/types";
import {
  MAX_MESH_NODES,
  MAX_REMOTE_MESH_NODES,
  NETWORK_WIZARD_STORAGE_KEY,
  draftFromNetworkStatus,
  emptyWizardDraft,
  initialWizardStep,
  isValidNetworkId,
  loadWizardDraft,
  parseMultilineList,
  sanitizeWizardDraft,
  saveWizardDraft,
  toggleSelectedNode,
  validateServerDraft,
} from "./networkWizard";

const status: NetworkStatus = {
  runtime: "connected",
  network_id: "net_00000000000000000000000000000001",
  network_name: "office",
  server: {
    coordination_url: "quic://coord.example:7443",
    relay_url: "quic://relay.example:7444",
  },
  local_node: {
    network_id: "net_00000000000000000000000000000001",
    node_id: "node_00000000000000000000000000000001",
    node_name: "desk",
    tenant_id: "default",
    online: true,
    capabilities: [],
    candidates: [],
    updated_at: "2026-12-29T00:00:00Z",
  },
  virtual_interface: {
    present: true,
    up: true,
    routes_installed: true,
  },
  peers: [],
  nodes: [],
  service_proxies: [],
  summary: {
    total_nodes: 1,
    online_nodes: 1,
    direct_peers: 0,
    relayed_peers: 0,
    unreachable_peers: 0,
    connecting_peers: 0,
  },
  updated_at: "2026-12-29T00:00:00Z",
  seq: 1,
};

describe("network wizard draft", () => {
  it("persists only non-sensitive fields and ignores injected secrets", () => {
    const storage = new Map<string, string>();
    const fakeStorage = {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => {
        storage.set(key, value);
      },
    };
    const draft = {
      ...emptyWizardDraft(),
      mode: "join" as const,
      coordination_url: " quic://coord.example:7443 ",
      network_id: "net_00000000000000000000000000000001",
      enrollment_token: "skein_enroll_secret",
      admin_key_file: "C:/secret/admin.key",
    };
    saveWizardDraft(draft as never, fakeStorage);
    const raw = storage.get(NETWORK_WIZARD_STORAGE_KEY) ?? "";
    expect(raw).not.toContain("skein_enroll_secret");
    expect(raw).not.toContain("admin.key");
    expect(loadWizardDraft(fakeStorage)).toMatchObject({
      mode: "join",
      coordination_url: "quic://coord.example:7443",
      network_id: "net_00000000000000000000000000000001",
    });
  });

  it("falls back to an empty draft for malformed storage", () => {
    const fakeStorage = {
      getItem: () => "{bad json",
    };
    expect(loadWizardDraft(fakeStorage)).toEqual(emptyWizardDraft());
  });

  it("sanitizes extra fields and parses deduplicated multiline lists", () => {
    expect(
      sanitizeWizardDraft({
        ...emptyWizardDraft(),
        ca_file: "  /tmp/ca.crt ",
        node_name: " office-pc ",
      } as never),
    ).toMatchObject({ ca_file: "/tmp/ca.crt", node_name: "office-pc" });
    expect(
      parseMultilineList(
        "quic://a.example:7443\n\n quic://b.example:7443 \nquic://a.example:7443\n",
      ),
    ).toEqual(["quic://a.example:7443", "quic://b.example:7443"]);
  });

  it("validates required server URL and network id format", () => {
    expect(validateServerDraft({ coordination_url: "", network_id: "" })).toEqual({
      coordinationUrl: "network.wizard.errorServerRequired",
    });
    expect(
      validateServerDraft({
        coordination_url: "quic://a:7443",
        network_id: "not-a-network",
      }),
    ).toEqual({ networkId: "network.wizard.errorNetworkId" });
    expect(isValidNetworkId("net_00000000000000000000000000000001")).toBe(true);
    expect(validateServerDraft({ coordination_url: "quic://a:7443", network_id: "" })).toEqual({});
  });

  it("starts on connect for active nodes and pre-fills server details", () => {
    expect(initialWizardStep(status)).toBe("connect");
    expect(initialWizardStep({ ...status, runtime: "disconnected" })).toBe("server");
    expect(initialWizardStep(null)).toBe("server");
    expect(draftFromNetworkStatus(emptyWizardDraft(), status)).toMatchObject({
      coordination_url: "quic://coord.example:7443",
      relay_url: "quic://relay.example:7444",
      network_id: "net_00000000000000000000000000000001",
      network_name: "office",
      node_name: "desk",
    });
  });

  it("toggles mesh selections, ignores the local node and enforces the 256 total limit", () => {
    const localId = "node_local";
    expect(toggleSelectedNode([], "node_a", localId)).toEqual(["node_a"]);
    expect(toggleSelectedNode(["node_a"], "node_a", localId)).toEqual([]);
    expect(toggleSelectedNode(["node_a", "node_b"], localId, localId)).toEqual(
      ["node_a", "node_b"],
    );
    expect(toggleSelectedNode(["node_a"], localId, localId)).toEqual(["node_a"]);

    const full = Array.from(
      { length: MAX_REMOTE_MESH_NODES },
      (_, index) => `node_${index}`,
    );
    expect(full.length + 1).toBe(MAX_MESH_NODES);
    const capped = toggleSelectedNode(full, "node_overflow", localId);
    expect(capped).toHaveLength(MAX_REMOTE_MESH_NODES);
    expect(capped).not.toContain("node_overflow");
  });
});
