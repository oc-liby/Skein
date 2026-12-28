import { describe, expect, it } from "vitest";
import type { Host } from "../api/types";
import {
  buildHostCreate,
  buildHostPatch,
  emptyHostForm,
  hostToForm,
  parseTags,
  validateHostForm,
} from "./hostForm";

function sampleHost(): Host {
  return {
    id: "host_0123456789abcdef0123456789abcdef",
    name: "Prod",
    hostname: "prod.example.com",
    port: 22,
    username: "deploy",
    description: "Primary",
    group: { id: "grp_0123456789abcdef0123456789abcdef", name: "Prod" },
    tags: ["prod", "web"],
    credential_ref: "cred_0123456789abcdef0123456789abcdef",
    proxy_url: "socks5://alice@127.0.0.1:1080",
    proxy_credential_ref: "cred_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    jump_host_ids: [],
    connect_timeout_ms: 10_000,
    keepalive_interval_s: 30,
    keepalive_max_misses: 3,
    encoding: "utf-8",
    host_key_policy: "accept_new",
    ssh_algorithms: {
      kex: [],
      ciphers: [],
      macs: [],
      host_key_algorithms: [],
    },
    reconnect_enabled: true,
    reconnect_max_attempts: 5,
    reconnect_initial_delay_ms: 500,
    reconnect_max_delay_ms: 30_000,
    revision: 4,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  };
}

describe("host form helpers", () => {
  it("deduplicates tags case-insensitively and trims values", () => {
    expect(parseTags(" Prod, prod ,web\nedge ")).toEqual(["Prod", "web", "edge"]);
  });

  it("requires core connection fields", () => {
    const errors = validateHostForm(emptyHostForm());
    expect(errors.name).toBe("validation.required");
    expect(errors.hostname).toBe("validation.required");
    expect(errors.username).toBe("validation.required");
    expect(errors.port).toBeUndefined();
  });

  it("rejects plaintext proxy passwords and proxy/jump conflicts", () => {
    const form = emptyHostForm();
    form.name = "Prod";
    form.hostname = "prod.example.com";
    form.username = "deploy";
    form.proxyUrl = "socks5://alice:secret@127.0.0.1:1080";
    form.jumpHostIds = ["host_0123456789abcdef0123456789abcdef"];
    const errors = validateHostForm(form);
    expect(errors.proxyUrl).toBe("validation.proxyPlainPassword");

    form.proxyUrl = "socks5://alice@127.0.0.1:1080";
    expect(validateHostForm(form).proxyUrl).toBe("validation.proxyJumpConflict");
  });

  it("builds a complete create payload", () => {
    const form = emptyHostForm();
    form.name = " Prod ";
    form.hostname = "prod.example.com";
    form.username = "deploy";
    form.tagsText = "prod, web, prod";
    form.encoding = "gbk";
    form.keepaliveIntervalS = "0";
    const payload = buildHostCreate(form);
    expect(payload.name).toBe("Prod");
    expect(payload.tags).toEqual(["prod", "web"]);
    expect(payload.encoding).toBe("gbk");
    expect(payload.keepalive_interval_s).toBe(0);
    expect(payload.connect_timeout_ms).toBe(10_000);
    expect(payload.ssh_algorithms.kex).toEqual([]);
  });

  it("creates PATCH payloads with explicit nulls for cleared nullable fields", () => {
    const host = sampleHost();
    const form = hostToForm(host);
    form.description = "";
    form.groupId = "";
    form.credentialRef = "";
    form.port = "2222";
    form.reconnectEnabled = false;
    const patch = buildHostPatch(host, form);
    expect(patch.description).toBeNull();
    expect(patch.group_id).toBeNull();
    expect(patch.credential_ref).toBeNull();
    expect(patch.port).toBe(2222);
    expect(patch.reconnect_enabled).toBe(false);
    expect(patch).not.toHaveProperty("name");
    expect(patch).not.toHaveProperty("proxy_url");
  });
});
