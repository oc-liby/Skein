import type { NetworkStatus } from "../api/types";

export type NetworkWizardStep = "server" | "agent" | "connect";
export type NetworkSetupMode = "admin" | "join";

export interface NetworkWizardDraft {
  mode: NetworkSetupMode;
  coordination_url: string;
  relay_url: string;
  failover_coordination_urls: string;
  failover_relay_urls: string;
  ca_file: string;
  network_id: string;
  network_name: string;
  node_name: string;
}

export interface ServerStepErrors {
  coordinationUrl?: string;
  networkId?: string;
}

export const NETWORK_WIZARD_STORAGE_KEY = "skein.network.wizard.v1";
export const MAX_MESH_NODES = 256;
export const MAX_REMOTE_MESH_NODES = MAX_MESH_NODES - 1;
export const NETWORK_WIZARD_STEPS: NetworkWizardStep[] = [
  "server",
  "agent",
  "connect",
];

export function emptyWizardDraft(): NetworkWizardDraft {
  return {
    mode: "admin",
    coordination_url: "",
    relay_url: "",
    failover_coordination_urls: "",
    failover_relay_urls: "",
    ca_file: "",
    network_id: "",
    network_name: "",
    node_name: "",
  };
}

function stringField(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** Keep only non-sensitive server/network fields; tokens and admin keys are never persisted. */
export function sanitizeWizardDraft(input: Partial<NetworkWizardDraft>): NetworkWizardDraft {
  return {
    mode: input.mode === "join" ? "join" : "admin",
    coordination_url: stringField(input.coordination_url).trim(),
    relay_url: stringField(input.relay_url).trim(),
    failover_coordination_urls: stringField(input.failover_coordination_urls),
    failover_relay_urls: stringField(input.failover_relay_urls),
    ca_file: stringField(input.ca_file).trim(),
    network_id: stringField(input.network_id).trim(),
    network_name: stringField(input.network_name).trim(),
    node_name: stringField(input.node_name).trim(),
  };
}

export function loadWizardDraft(
  storage: Pick<Storage, "getItem"> | null = typeof window !== "undefined"
    ? window.localStorage
    : null,
): NetworkWizardDraft {
  if (!storage) return emptyWizardDraft();
  try {
    const raw = storage.getItem(NETWORK_WIZARD_STORAGE_KEY);
    if (!raw) return emptyWizardDraft();
    const parsed = JSON.parse(raw) as Partial<NetworkWizardDraft>;
    return sanitizeWizardDraft(parsed);
  } catch {
    return emptyWizardDraft();
  }
}

export function saveWizardDraft(
  draft: NetworkWizardDraft,
  storage: Pick<Storage, "setItem"> | null = typeof window !== "undefined"
    ? window.localStorage
    : null,
): void {
  if (!storage) return;
  try {
    storage.setItem(
      NETWORK_WIZARD_STORAGE_KEY,
      JSON.stringify(sanitizeWizardDraft(draft)),
    );
  } catch {
    // Local draft persistence is best-effort.
  }
}

export function parseMultilineList(value: string): string[] {
  const output: string[] = [];
  for (const line of value.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed && !output.includes(trimmed)) {
      output.push(trimmed);
    }
  }
  return output;
}

/** Toggle a remote node selection while keeping room for the local node (1..256 total). */
export function toggleSelectedNode(
  selected: readonly string[],
  nodeId: string,
  localNodeId?: string | null,
): string[] {
  if (localNodeId && nodeId === localNodeId) {
    return selected.filter((id) => id !== nodeId);
  }
  if (selected.includes(nodeId)) {
    return selected.filter((id) => id !== nodeId);
  }
  if (selected.length >= MAX_REMOTE_MESH_NODES) {
    return [...selected];
  }
  return [...selected, nodeId];
}

export function isValidNetworkId(value: string): boolean {
  return /^net_[0-9a-fA-F]{32}$/.test(value.trim());
}

export function validateServerDraft(
  draft: Pick<NetworkWizardDraft, "coordination_url" | "network_id">,
): ServerStepErrors {
  const errors: ServerStepErrors = {};
  if (!draft.coordination_url.trim()) {
    errors.coordinationUrl = "network.wizard.errorServerRequired";
  }
  if (draft.network_id.trim() && !isValidNetworkId(draft.network_id)) {
    errors.networkId = "network.wizard.errorNetworkId";
  }
  return errors;
}

export function initialWizardStep(status: NetworkStatus | null): NetworkWizardStep {
  if (
    status &&
    (status.runtime === "connected" || status.runtime === "reconnecting")
  ) {
    return "connect";
  }
  return "server";
}

export function draftFromNetworkStatus(
  base: NetworkWizardDraft,
  status: NetworkStatus | null,
): NetworkWizardDraft {
  if (!status) return base;
  return sanitizeWizardDraft({
    ...base,
    coordination_url:
      base.coordination_url || status.server?.coordination_url || "",
    relay_url: base.relay_url || status.server?.relay_url || "",
    network_id: base.network_id || status.network_id || "",
    network_name: base.network_name || status.network_name || "",
    node_name: base.node_name || status.local_node?.node_name || "",
  });
}
