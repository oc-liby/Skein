import { describe, expect, it } from "vitest";
import {
  NETWORK_ACTIVE_SERVER_STORAGE_KEY,
  NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
  emptyNetworkServerForm,
  formFromNetworkServer,
  inputFromNetworkServerForm,
  loadActiveServerId,
  loadConnectedServerRecords,
  markServerConnected,
  sanitizeConnectedServerRecords,
  saveActiveServerId,
  unmarkServerConnected,
  validateNetworkServerForm,
} from "./networkServers";
import type { NetworkServer } from "../api/types";

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    storage: {
      getItem: (key: string) => map.get(key) ?? null,
      setItem: (key: string, value: string) => {
        map.set(key, value);
      },
      removeItem: (key: string) => {
        map.delete(key);
      },
    },
    map,
  };
}

describe("network server local bookkeeping", () => {
  it("persists only server ids and latency, never injected admin paths", () => {
    const records = sanitizeConnectedServerRecords([
      {
        id: "nsrv_1",
        connected_at: "2026-12-30T00:00:00Z",
        latency_ms: 12.4,
        admin_key_file: "/secret/admin.key",
        token: "skein_enroll_secret",
      },
      { id: "nsrv_1", connected_at: "later" },
      { id: "  ", connected_at: "bad" },
    ]);
    expect(records).toEqual([
      {
        id: "nsrv_1",
        connected_at: "2026-12-30T00:00:00Z",
        latency_ms: 12,
      },
    ]);
    expect(JSON.stringify(records)).not.toContain("admin.key");
    expect(JSON.stringify(records)).not.toContain("skein_enroll_secret");
  });

  it("marks, unmarks, and remembers the active server", () => {
    const { storage, map } = memoryStorage();
    markServerConnected("nsrv_1", 18, storage);
    const records = markServerConnected("nsrv_2", null, storage);
    expect(records.map((record) => record.id)).toEqual(["nsrv_1", "nsrv_2"]);
    expect(
      loadConnectedServerRecords(storage).map((record) => record.id),
    ).toEqual(["nsrv_1", "nsrv_2"]);

    expect(unmarkServerConnected("nsrv_1", storage).map((r) => r.id)).toEqual([
      "nsrv_2",
    ]);
    saveActiveServerId("nsrv_2", storage);
    expect(loadActiveServerId(storage)).toBe("nsrv_2");
    saveActiveServerId(null, storage);
    expect(map.has(NETWORK_ACTIVE_SERVER_STORAGE_KEY)).toBe(false);
    expect(map.has(NETWORK_CONNECTED_SERVERS_STORAGE_KEY)).toBe(true);
  });

  it("falls back safely for malformed storage", () => {
    const { storage } = memoryStorage();
    storage.setItem(NETWORK_CONNECTED_SERVERS_STORAGE_KEY, "{bad json");
    expect(loadConnectedServerRecords(storage)).toEqual([]);
  });

  it("validates server forms and converts them into daemon inputs", () => {
    const form = {
      ...emptyNetworkServerForm(),
      name: "  office  ",
      coordination_url: " quic://coord.example:7443 ",
      failover_coordination_urls: "quic://b.example:7443\n\nquic://b.example:7443",
      ca_file: " /keys/ca.crt ",
      admin_url: "https://127.0.0.1:7445",
      admin_cert_file: "/keys/admin.crt",
      admin_key_file: "/keys/admin.key",
    };
    const partialAdmin = validateNetworkServerForm(form);
    expect(partialAdmin.admin).toBe("network.serverAdminIncomplete");

    const complete = {
      ...form,
      admin_ca_file: " /keys/admin-ca.crt ",
    };
    expect(validateNetworkServerForm(complete)).toEqual({});
    const input = inputFromNetworkServerForm(complete);
    expect(input).toMatchObject({
      name: "office",
      coordination_url: "quic://coord.example:7443",
      relay_url: null,
      ca_file: "/keys/ca.crt",
      admin_url: "https://127.0.0.1:7445",
      admin_ca_file: "/keys/admin-ca.crt",
    });
    expect(input.failover_coordination_urls).toEqual([
      "quic://b.example:7443",
    ]);

    const server: NetworkServer = {
      id: "nsrv_00000000000000000000000000000001",
      name: "office",
      coordination_url: "quic://coord.example:7443",
      relay_url: "quic://relay.example:7444",
      failover_coordination_urls: [],
      failover_relay_urls: [],
      ca_file: "/keys/ca.crt",
      network_id: "net_00000000000000000000000000000001",
      network_name: "Office",
      admin_url: "https://127.0.0.1:7445",
      admin_cert_file: "/keys/admin.crt",
      admin_key_file: "/keys/admin.key",
      admin_ca_file: "/keys/admin-ca.crt",
      created_at: "2026-12-30T00:00:00Z",
      updated_at: "2026-12-30T00:00:00Z",
    };
    expect(formFromNetworkServer(server)).toMatchObject({
      name: "office",
      coordination_url: "quic://coord.example:7443",
      admin_key_file: "/keys/admin.key",
    });
  });
});
