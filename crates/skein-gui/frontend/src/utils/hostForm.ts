import type {
  Host,
  HostCreate,
  HostKeyPolicy,
  HostPatch,
  SshAlgorithmPreferences,
} from "../api/types";
import {
  isValidCredentialRef,
  isValidNodeId,
} from "./ids";

export const ENCODINGS = [
  "utf-8",
  "gbk",
  "gb18030",
  "big5",
  "shift_jis",
  "euc-jp",
  "latin1",
  "windows-1252",
] as const;

export const HOST_KEY_POLICIES: HostKeyPolicy[] = [
  "accept_new",
  "strict",
  "insecure",
];

export const DEFAULT_SSH_ALGORITHMS: SshAlgorithmPreferences = {
  kex: [],
  ciphers: [],
  macs: [],
  host_key_algorithms: [],
};

export interface HostFormState {
  name: string;
  hostname: string;
  port: string;
  username: string;
  description: string;
  groupId: string;
  tagsText: string;
  credentialRef: string;
  networkNodeId: string;
  proxyUrl: string;
  proxyCredentialRef: string;
  jumpHostIds: string[];
  connectTimeoutMs: string;
  keepaliveIntervalS: string;
  keepaliveMaxMisses: string;
  encoding: string;
  hostKeyPolicy: HostKeyPolicy;
  knownHostsPath: string;
  hostKeyPin: string;
  kex: string;
  ciphers: string;
  macs: string;
  hostKeyAlgorithms: string;
  reconnectEnabled: boolean;
  reconnectMaxAttempts: string;
  reconnectInitialDelayMs: string;
  reconnectMaxDelayMs: string;
}

export function emptyHostForm(): HostFormState {
  return {
    name: "",
    hostname: "",
    port: "22",
    username: "",
    description: "",
    groupId: "",
    tagsText: "",
    credentialRef: "",
    networkNodeId: "",
    proxyUrl: "",
    proxyCredentialRef: "",
    jumpHostIds: [],
    connectTimeoutMs: "10000",
    keepaliveIntervalS: "30",
    keepaliveMaxMisses: "3",
    encoding: "utf-8",
    hostKeyPolicy: "accept_new",
    knownHostsPath: "",
    hostKeyPin: "",
    kex: "",
    ciphers: "",
    macs: "",
    hostKeyAlgorithms: "",
    reconnectEnabled: true,
    reconnectMaxAttempts: "5",
    reconnectInitialDelayMs: "500",
    reconnectMaxDelayMs: "30000",
  };
}

export function hostToForm(host: Host): HostFormState {
  return {
    name: host.name,
    hostname: host.hostname,
    port: String(host.port),
    username: host.username,
    description: host.description ?? "",
    groupId: host.group?.id ?? "",
    tagsText: host.tags.join(", "),
    credentialRef: host.credential_ref ?? "",
    networkNodeId: host.network_node_id ?? "",
    proxyUrl: host.proxy_url ?? "",
    proxyCredentialRef: host.proxy_credential_ref ?? "",
    jumpHostIds: [...(host.jump_host_ids ?? [])],
    connectTimeoutMs: String(host.connect_timeout_ms),
    keepaliveIntervalS: String(host.keepalive_interval_s),
    keepaliveMaxMisses: String(host.keepalive_max_misses),
    encoding: host.encoding,
    hostKeyPolicy: host.host_key_policy,
    knownHostsPath: host.known_hosts_path ?? "",
    hostKeyPin: host.host_key_pin ?? "",
    kex: host.ssh_algorithms.kex.join(", "),
    ciphers: host.ssh_algorithms.ciphers.join(", "),
    macs: host.ssh_algorithms.macs.join(", "),
    hostKeyAlgorithms: host.ssh_algorithms.host_key_algorithms.join(", "),
    reconnectEnabled: host.reconnect_enabled,
    reconnectMaxAttempts: String(host.reconnect_max_attempts),
    reconnectInitialDelayMs: String(host.reconnect_initial_delay_ms),
    reconnectMaxDelayMs: String(host.reconnect_max_delay_ms),
  };
}

export function parseTags(text: string): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of text.split(/[,\n]/)) {
    const tag = raw.trim();
    if (!tag) continue;
    const key = tag.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(tag);
  }
  return result;
}

export function parseAlgorithmList(text: string): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of text.split(",")) {
    const value = raw.trim();
    if (!value || seen.has(value)) continue;
    seen.add(value);
    result.push(value);
  }
  return result;
}

function nullable(value: string): string | null {
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

function parseInteger(value: string): number {
  const trimmed = value.trim();
  if (!/^-?\d+$/.test(trimmed)) return Number.NaN;
  return Number(trimmed);
}

export function buildHostCreate(form: HostFormState): HostCreate {
  return {
    name: form.name.trim(),
    hostname: form.hostname.trim(),
    port: parseInteger(form.port),
    username: form.username.trim(),
    description: nullable(form.description),
    group_id: nullable(form.groupId),
    tags: parseTags(form.tagsText),
    credential_ref: nullable(form.credentialRef),
    network_node_id: nullable(form.networkNodeId),
    proxy_url: nullable(form.proxyUrl),
    proxy_credential_ref: nullable(form.proxyCredentialRef),
    jump_host_ids: [...form.jumpHostIds],
    connect_timeout_ms: parseInteger(form.connectTimeoutMs),
    keepalive_interval_s: parseInteger(form.keepaliveIntervalS),
    keepalive_max_misses: parseInteger(form.keepaliveMaxMisses),
    encoding: form.encoding,
    host_key_policy: form.hostKeyPolicy,
    known_hosts_path: nullable(form.knownHostsPath),
    host_key_pin: nullable(form.hostKeyPin),
    ssh_algorithms: {
      kex: parseAlgorithmList(form.kex),
      ciphers: parseAlgorithmList(form.ciphers),
      macs: parseAlgorithmList(form.macs),
      host_key_algorithms: parseAlgorithmList(form.hostKeyAlgorithms),
    },
    reconnect_enabled: form.reconnectEnabled,
    reconnect_max_attempts: parseInteger(form.reconnectMaxAttempts),
    reconnect_initial_delay_ms: parseInteger(form.reconnectInitialDelayMs),
    reconnect_max_delay_ms: parseInteger(form.reconnectMaxDelayMs),
  };
}

function sameArray(left: string[], right: string[]): boolean {
  return (
    left.length === right.length &&
    left.every((value, index) => value === right[index])
  );
}

export function buildHostPatch(original: Host, form: HostFormState): HostPatch {
  const patch: HostPatch = {};
  const name = form.name.trim();
  if (name !== original.name) patch.name = name;
  const hostname = form.hostname.trim();
  if (hostname !== original.hostname) patch.hostname = hostname;
  const port = parseInteger(form.port);
  if (port !== original.port) patch.port = port;
  const username = form.username.trim();
  if (username !== original.username) patch.username = username;
  const description = nullable(form.description);
  if (description !== (original.description ?? null)) {
    patch.description = description;
  }
  const groupId = nullable(form.groupId);
  if (groupId !== (original.group?.id ?? null)) {
    patch.group_id = groupId;
  }
  const tags = parseTags(form.tagsText);
  if (!sameArray(tags, original.tags)) patch.tags = tags;
  const credentialRef = nullable(form.credentialRef);
  if (credentialRef !== (original.credential_ref ?? null)) {
    patch.credential_ref = credentialRef;
  }
  const networkNodeId = nullable(form.networkNodeId);
  if (networkNodeId !== (original.network_node_id ?? null)) {
    patch.network_node_id = networkNodeId;
  }
  const proxyUrl = nullable(form.proxyUrl);
  if (proxyUrl !== (original.proxy_url ?? null)) patch.proxy_url = proxyUrl;
  const proxyCredentialRef = nullable(form.proxyCredentialRef);
  if (proxyCredentialRef !== (original.proxy_credential_ref ?? null)) {
    patch.proxy_credential_ref = proxyCredentialRef;
  }
  if (!sameArray(form.jumpHostIds, original.jump_host_ids ?? [])) {
    patch.jump_host_ids = [...form.jumpHostIds];
  }
  const connectTimeoutMs = parseInteger(form.connectTimeoutMs);
  if (connectTimeoutMs !== original.connect_timeout_ms) {
    patch.connect_timeout_ms = connectTimeoutMs;
  }
  const keepaliveIntervalS = parseInteger(form.keepaliveIntervalS);
  if (keepaliveIntervalS !== original.keepalive_interval_s) {
    patch.keepalive_interval_s = keepaliveIntervalS;
  }
  const keepaliveMaxMisses = parseInteger(form.keepaliveMaxMisses);
  if (keepaliveMaxMisses !== original.keepalive_max_misses) {
    patch.keepalive_max_misses = keepaliveMaxMisses;
  }
  if (form.encoding !== original.encoding) patch.encoding = form.encoding;
  if (form.hostKeyPolicy !== original.host_key_policy) {
    patch.host_key_policy = form.hostKeyPolicy;
  }
  const knownHostsPath = nullable(form.knownHostsPath);
  if (knownHostsPath !== (original.known_hosts_path ?? null)) {
    patch.known_hosts_path = knownHostsPath;
  }
  const hostKeyPin = nullable(form.hostKeyPin);
  if (hostKeyPin !== (original.host_key_pin ?? null)) {
    patch.host_key_pin = hostKeyPin;
  }
  const algorithms: SshAlgorithmPreferences = {
    kex: parseAlgorithmList(form.kex),
    ciphers: parseAlgorithmList(form.ciphers),
    macs: parseAlgorithmList(form.macs),
    host_key_algorithms: parseAlgorithmList(form.hostKeyAlgorithms),
  };
  if (
    !sameArray(algorithms.kex, original.ssh_algorithms.kex) ||
    !sameArray(algorithms.ciphers, original.ssh_algorithms.ciphers) ||
    !sameArray(algorithms.macs, original.ssh_algorithms.macs) ||
    !sameArray(
      algorithms.host_key_algorithms,
      original.ssh_algorithms.host_key_algorithms,
    )
  ) {
    patch.ssh_algorithms = algorithms;
  }
  if (form.reconnectEnabled !== original.reconnect_enabled) {
    patch.reconnect_enabled = form.reconnectEnabled;
  }
  const reconnectMaxAttempts = parseInteger(form.reconnectMaxAttempts);
  if (reconnectMaxAttempts !== original.reconnect_max_attempts) {
    patch.reconnect_max_attempts = reconnectMaxAttempts;
  }
  const reconnectInitialDelayMs = parseInteger(form.reconnectInitialDelayMs);
  if (reconnectInitialDelayMs !== original.reconnect_initial_delay_ms) {
    patch.reconnect_initial_delay_ms = reconnectInitialDelayMs;
  }
  const reconnectMaxDelayMs = parseInteger(form.reconnectMaxDelayMs);
  if (reconnectMaxDelayMs !== original.reconnect_max_delay_ms) {
    patch.reconnect_max_delay_ms = reconnectMaxDelayMs;
  }
  return patch;
}

export interface HostFormValidationOptions {
  excludeHostId?: string;
}

export function validateHostForm(
  form: HostFormState,
  options: HostFormValidationOptions = {},
): Record<string, string> {
  const errors: Record<string, string> = {};
  const name = form.name.trim();
  if (!name) errors.name = "validation.required";
  else if ([...name].length > 128) errors.name = "validation.nameTooLong";

  const hostname = form.hostname.trim();
  if (!hostname) {
    errors.hostname = "validation.required";
  } else if (hostname.includes("://")) {
    errors.hostname = "validation.hostnameUrl";
  } else {
    const unwrapped = hostname.replace(/^\[(.*)\]$/, "$1");
    if (!unwrapped || unwrapped.length > 253) {
      errors.hostname = "validation.hostnameLength";
    } else if (/[\s/\\\u0000-\u001f\u007f]/.test(unwrapped)) {
      errors.hostname = "validation.hostnameChars";
    }
  }

  const username = form.username.trim();
  if (!username) errors.username = "validation.required";
  else if ([...username].length > 64 || /\s/.test(username)) {
    errors.username = "validation.usernameInvalid";
  }

  const port = parseInteger(form.port);
  if (!Number.isInteger(port) || port < 1 || port > 65_535) {
    errors.port = "validation.port";
  }

  const description = form.description.trim();
  if (description.length > 1024) {
    errors.description = "validation.descriptionTooLong";
  }

  const tags = parseTags(form.tagsText);
  if (tags.length > 32) {
    errors.tagsText = "validation.tooManyTags";
  } else if (tags.some((tag) => [...tag].length > 32 || /\s/.test(tag))) {
    errors.tagsText = "validation.tagInvalid";
  }

  const credentialRef = form.credentialRef.trim();
  if (credentialRef && !isValidCredentialRef(credentialRef)) {
    errors.credentialRef = "validation.credentialRef";
  }
  const proxyCredentialRef = form.proxyCredentialRef.trim();
  if (proxyCredentialRef && !isValidCredentialRef(proxyCredentialRef)) {
    errors.proxyCredentialRef = "validation.credentialRef";
  }
  const networkNodeId = form.networkNodeId.trim();
  if (networkNodeId && !isValidNodeId(networkNodeId)) {
    errors.networkNodeId = "validation.nodeId";
  }

  const proxyUrl = form.proxyUrl.trim();
  if (proxyCredentialRef && !proxyUrl) {
    errors.proxyCredentialRef = "validation.proxyCredentialNeedsUrl";
  }
  if (proxyUrl) {
    if (!/^(socks5|http):\/\//.test(proxyUrl)) {
      errors.proxyUrl = "validation.proxyScheme";
    } else if (/[\s\u0000-\u001f\u007f]/.test(proxyUrl)) {
      errors.proxyUrl = "validation.proxyChars";
    } else {
      const rest = proxyUrl.replace(/^(socks5|http):\/\//, "");
      const authority = rest.split("/")[0];
      if (rest.includes("?") || rest.includes("#") || rest.includes("/")) {
        errors.proxyUrl = "validation.proxyPath";
      } else if (/^[^@]+:[^@]*@/.test(authority)) {
        errors.proxyUrl = "validation.proxyPlainPassword";
      } else if (proxyCredentialRef && !authority.includes("@")) {
        errors.proxyCredentialRef = "validation.proxyCredentialNeedsUser";
      }
    }
    if (form.jumpHostIds.length > 0 && !errors.proxyUrl) {
      errors.proxyUrl = "validation.proxyJumpConflict";
    }
  }

  if (form.jumpHostIds.length > 16) {
    errors.jumpHostIds = "validation.tooManyJumps";
  } else if (new Set(form.jumpHostIds).size !== form.jumpHostIds.length) {
    errors.jumpHostIds = "validation.duplicateJump";
  } else if (
    options.excludeHostId &&
    form.jumpHostIds.includes(options.excludeHostId)
  ) {
    errors.jumpHostIds = "validation.selfJump";
  }

  const connectTimeoutMs = parseInteger(form.connectTimeoutMs);
  if (connectTimeoutMs < 500 || connectTimeoutMs > 120_000) {
    errors.connectTimeoutMs = "validation.connectTimeout";
  }
  const keepaliveIntervalS = parseInteger(form.keepaliveIntervalS);
  if (
    keepaliveIntervalS !== 0 &&
    (keepaliveIntervalS < 5 || keepaliveIntervalS > 3_600)
  ) {
    errors.keepaliveIntervalS = "validation.keepaliveInterval";
  }
  const keepaliveMaxMisses = parseInteger(form.keepaliveMaxMisses);
  if (keepaliveMaxMisses < 1 || keepaliveMaxMisses > 20) {
    errors.keepaliveMaxMisses = "validation.keepaliveMisses";
  }
  if (!(ENCODINGS as readonly string[]).includes(form.encoding)) {
    errors.encoding = "validation.encoding";
  }

  const hostKeyPin = form.hostKeyPin.trim();
  if (hostKeyPin && !/^(SHA256|SHA512):[A-Za-z0-9+/=]+$/.test(hostKeyPin)) {
    errors.hostKeyPin = "validation.hostKeyPin";
  }
  const knownHostsPath = form.knownHostsPath.trim();
  if (knownHostsPath.length > 4096 || /[\u0000-\u001f\u007f]/.test(knownHostsPath)) {
    errors.knownHostsPath = "validation.knownHostsPath";
  }

  if (form.reconnectEnabled) {
    const maxAttempts = parseInteger(form.reconnectMaxAttempts);
    const initial = parseInteger(form.reconnectInitialDelayMs);
    const max = parseInteger(form.reconnectMaxDelayMs);
    if (maxAttempts < 1 || maxAttempts > 100) {
      errors.reconnectMaxAttempts = "validation.reconnectAttempts";
    }
    if (initial < 50 || initial > 60_000) {
      errors.reconnectInitialDelayMs = "validation.reconnectInitial";
    }
    if (max < 50 || max > 300_000) {
      errors.reconnectMaxDelayMs = "validation.reconnectMax";
    } else if (max < initial) {
      errors.reconnectMaxDelayMs = "validation.reconnectOrder";
    }
  }

  return errors;
}
