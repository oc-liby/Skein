import type { NetworkServer, NetworkServerInput } from "../api/types";
import { isValidNetworkId, parseMultilineList } from "./networkWizard";

export const NETWORK_CONNECTED_SERVERS_STORAGE_KEY =
  "skein.network.connectedServers.v1";
export const NETWORK_ACTIVE_SERVER_STORAGE_KEY = "skein.network.activeServer.v1";

type ReadStorage = Pick<Storage, "getItem">;
type WriteStorage = Pick<Storage, "setItem"> &
  Partial<Pick<Storage, "removeItem">>;

export interface ConnectedServerRecord {
  id: string;
  connected_at: string;
  latency_ms?: number | null;
}

export interface NetworkServerFormState {
  name: string;
  coordination_url: string;
  relay_url: string;
  failover_coordination_urls: string;
  failover_relay_urls: string;
  ca_file: string;
  network_id: string;
  network_name: string;
  admin_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
}

export interface NetworkServerFormErrors {
  name?: string;
  coordinationUrl?: string;
  networkId?: string;
  admin?: string;
  adminUrl?: string;
}

function defaultReadStorage(): ReadStorage | null {
  return typeof window !== "undefined" ? window.localStorage : null;
}

function defaultWriteStorage(): WriteStorage | null {
  return typeof window !== "undefined" ? window.localStorage : null;
}

function stringField(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** Only non-sensitive connection bookkeeping is persisted; admin paths stay in daemon storage. */
export function sanitizeConnectedServerRecords(
  input: unknown,
): ConnectedServerRecord[] {
  if (!Array.isArray(input)) return [];
  const seen = new Set<string>();
  const records: ConnectedServerRecord[] = [];
  for (const item of input) {
    if (!item || typeof item !== "object") continue;
    const candidate = item as Record<string, unknown>;
    const id = stringField(candidate.id).trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const latency = candidate.latency_ms;
    records.push({
      id,
      connected_at:
        stringField(candidate.connected_at).trim() || new Date(0).toISOString(),
      latency_ms:
        typeof latency === "number" && Number.isFinite(latency)
          ? Math.max(0, Math.round(latency))
          : null,
    });
  }
  return records;
}

export function loadConnectedServerRecords(
  storage: ReadStorage | null = defaultReadStorage(),
): ConnectedServerRecord[] {
  if (!storage) return [];
  try {
    const raw = storage.getItem(NETWORK_CONNECTED_SERVERS_STORAGE_KEY);
    if (!raw) return [];
    return sanitizeConnectedServerRecords(JSON.parse(raw));
  } catch {
    return [];
  }
}

export function saveConnectedServerRecords(
  records: readonly ConnectedServerRecord[],
  storage: WriteStorage | null = defaultWriteStorage(),
): void {
  if (!storage) return;
  try {
    storage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify(sanitizeConnectedServerRecords(records)),
    );
  } catch {
    // Connection bookkeeping is best-effort.
  }
}

export function markServerConnected(
  id: string,
  latencyMs?: number | null,
  storage: WriteStorage | null = defaultWriteStorage(),
): ConnectedServerRecord[] {
  const current = loadConnectedServerRecords(storage as ReadStorage | null).filter(
    (record) => record.id !== id,
  );
  const next: ConnectedServerRecord[] = [
    ...current,
    {
      id,
      connected_at: new Date().toISOString(),
      latency_ms:
        typeof latencyMs === "number" && Number.isFinite(latencyMs)
          ? Math.max(0, Math.round(latencyMs))
          : null,
    },
  ];
  saveConnectedServerRecords(next, storage);
  return next;
}

export function unmarkServerConnected(
  id: string,
  storage: WriteStorage | null = defaultWriteStorage(),
): ConnectedServerRecord[] {
  const next = loadConnectedServerRecords(storage as ReadStorage | null).filter(
    (record) => record.id !== id,
  );
  saveConnectedServerRecords(next, storage);
  return next;
}

export function loadActiveServerId(
  storage: ReadStorage | null = defaultReadStorage(),
): string | null {
  if (!storage) return null;
  try {
    return storage.getItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY)?.trim() || null;
  } catch {
    return null;
  }
}

export function saveActiveServerId(
  id: string | null,
  storage: WriteStorage | null = defaultWriteStorage(),
): void {
  if (!storage) return;
  try {
    if (id) {
      storage.setItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY, id);
    } else {
      storage.removeItem?.(NETWORK_ACTIVE_SERVER_STORAGE_KEY);
    }
  } catch {
    // Active-server selection is best-effort.
  }
}

export function emptyNetworkServerForm(): NetworkServerFormState {
  return {
    name: "",
    coordination_url: "",
    relay_url: "",
    failover_coordination_urls: "",
    failover_relay_urls: "",
    ca_file: "",
    network_id: "",
    network_name: "",
    admin_url: "",
    admin_cert_file: "",
    admin_key_file: "",
    admin_ca_file: "",
  };
}

export function formFromNetworkServer(
  server: NetworkServer,
): NetworkServerFormState {
  return {
    name: server.name,
    coordination_url: server.coordination_url,
    relay_url: stringField(server.relay_url),
    failover_coordination_urls: (server.failover_coordination_urls ?? []).join(
      "\n",
    ),
    failover_relay_urls: (server.failover_relay_urls ?? []).join("\n"),
    ca_file: stringField(server.ca_file),
    network_id: stringField(server.network_id),
    network_name: stringField(server.network_name),
    admin_url: stringField(server.admin_url),
    admin_cert_file: stringField(server.admin_cert_file),
    admin_key_file: stringField(server.admin_key_file),
    admin_ca_file: stringField(server.admin_ca_file),
  };
}

export function validateNetworkServerForm(
  form: NetworkServerFormState,
): NetworkServerFormErrors {
  const errors: NetworkServerFormErrors = {};
  if (!form.name.trim()) {
    errors.name = "network.serverNameRequired";
  }
  if (!form.coordination_url.trim()) {
    errors.coordinationUrl = "network.wizard.errorServerRequired";
  }
  if (form.network_id.trim() && !isValidNetworkId(form.network_id)) {
    errors.networkId = "network.wizard.errorNetworkId";
  }
  const adminUrl = form.admin_url.trim();
  const adminFields = [
    adminUrl,
    form.admin_cert_file.trim(),
    form.admin_key_file.trim(),
    form.admin_ca_file.trim(),
  ];
  const filled = adminFields.filter(Boolean).length;
  if (filled > 0 && filled < adminFields.length) {
    errors.admin = "network.serverAdminIncomplete";
  } else if (adminUrl && !adminUrl.startsWith("https://")) {
    errors.adminUrl = "network.serverAdminHttps";
  }
  return errors;
}

export function inputFromNetworkServerForm(
  form: NetworkServerFormState,
): NetworkServerInput {
  const optional = (value: string) => value.trim() || null;
  return {
    name: form.name.trim(),
    coordination_url: form.coordination_url.trim(),
    relay_url: optional(form.relay_url),
    failover_coordination_urls: parseMultilineList(
      form.failover_coordination_urls,
    ),
    failover_relay_urls: parseMultilineList(form.failover_relay_urls),
    ca_file: optional(form.ca_file),
    network_id: optional(form.network_id),
    network_name: optional(form.network_name),
    admin_url: optional(form.admin_url),
    admin_cert_file: optional(form.admin_cert_file),
    admin_key_file: optional(form.admin_key_file),
    admin_ca_file: optional(form.admin_ca_file),
  };
}
