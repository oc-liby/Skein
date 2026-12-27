import type { SettingItem } from "../api/types";
import { isValidCredentialRef } from "./ids";

export type SettingEditorKind =
  | "integer"
  | "verify_mode"
  | "credential_ref"
  | "boolean"
  | "json_or_string";

export interface SettingSchema {
  kind: SettingEditorKind;
  min?: number;
  max?: number;
}

export const SETTING_SCHEMA: Record<string, SettingSchema> = {
  "transfer.max_file_bytes": {
    kind: "integer",
    min: 1,
    max: 68_719_476_736,
  },
  "transfer.chunk_size_bytes": {
    kind: "integer",
    min: 4_096,
    max: 4_194_304,
  },
  "transfer.verify_mode": { kind: "verify_mode" },
  "events.retention_max_rows": {
    kind: "integer",
    min: 100,
    max: 10_000_000,
  },
  "events.retention_max_age_hours": {
    kind: "integer",
    min: 0,
    max: 87_600,
  },
  "audit.retention_max_rows": {
    kind: "integer",
    min: 100,
    max: 10_000_000,
  },
  "forward.traffic_retention_max_rows": {
    kind: "integer",
    min: 100,
    max: 10_000_000,
  },
  "forward.traffic_retention_max_age_hours": {
    kind: "integer",
    min: 0,
    max: 87_600,
  },
  "forward.traffic_sample_interval_s": {
    kind: "integer",
    min: 1,
    max: 3_600,
  },
  "diagnostics.log_tail_lines": {
    kind: "integer",
    min: 10,
    max: 5_000,
  },
  "proxy.default_credential_ref": { kind: "credential_ref" },
};

export function settingSchema(key: string): SettingSchema {
  return SETTING_SCHEMA[key] ?? { kind: "json_or_string" };
}

export function displaySettingValue(value: unknown): string {
  if (value === null || value === undefined) return "null";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

export type SettingCoerceErrorKey =
  | "validation.integer"
  | "validation.tooSmall"
  | "validation.tooLarge"
  | "validation.verifyMode"
  | "validation.credentialRef"
  | "validation.boolean";

export interface SettingCoerceError {
  key: SettingCoerceErrorKey;
  vars?: Record<string, number>;
}

export type SettingCoerceResult =
  | { ok: true; value: unknown }
  | { ok: false; error: SettingCoerceError };

export function coerceSettingValue(
  key: string,
  raw: string,
): SettingCoerceResult {
  const schema = settingSchema(key);
  const trimmed = raw.trim();
  switch (schema.kind) {
    case "integer": {
      if (!/^-?\d+$/.test(trimmed)) {
        return { ok: false, error: { key: "validation.integer" } };
      }
      const value = Number(trimmed);
      if (!Number.isSafeInteger(value)) {
        return { ok: false, error: { key: "validation.integer" } };
      }
      if (schema.min !== undefined && value < schema.min) {
        return {
          ok: false,
          error: { key: "validation.tooSmall", vars: { min: schema.min } },
        };
      }
      if (schema.max !== undefined && value > schema.max) {
        return {
          ok: false,
          error: { key: "validation.tooLarge", vars: { max: schema.max } },
        };
      }
      return { ok: true, value };
    }
    case "verify_mode":
      if (trimmed !== "size" && trimmed !== "sha256") {
        return { ok: false, error: { key: "validation.verifyMode" } };
      }
      return { ok: true, value: trimmed };
    case "credential_ref":
      if (trimmed === "" || trimmed === "null") {
        return { ok: true, value: null };
      }
      if (!isValidCredentialRef(trimmed)) {
        return { ok: false, error: { key: "validation.credentialRef" } };
      }
      return { ok: true, value: trimmed };
    case "boolean":
      if (trimmed !== "true" && trimmed !== "false") {
        return { ok: false, error: { key: "validation.boolean" } };
      }
      return { ok: true, value: trimmed === "true" };
    case "json_or_string":
      if (trimmed === "") return { ok: true, value: "" };
      try {
        return { ok: true, value: JSON.parse(raw) };
      } catch {
        return { ok: true, value: raw };
      }
  }
}

export function editorValueFor(item: SettingItem): string {
  if (item.value === null || item.value === undefined) return "";
  return displaySettingValue(item.value);
}

export function settingDescriptionKey(key: string): string | null {
  switch (key) {
    case "transfer.max_file_bytes":
      return "settings.desc.transfer.max_file_bytes";
    case "transfer.chunk_size_bytes":
      return "settings.desc.transfer.chunk_size_bytes";
    case "transfer.verify_mode":
      return "settings.desc.transfer.verify_mode";
    case "events.retention_max_rows":
      return "settings.desc.events.retention_max_rows";
    case "events.retention_max_age_hours":
      return "settings.desc.events.retention_max_age_hours";
    case "audit.retention_max_rows":
      return "settings.desc.audit.retention_max_rows";
    case "forward.traffic_retention_max_rows":
      return "settings.desc.forward.traffic_retention_max_rows";
    case "forward.traffic_retention_max_age_hours":
      return "settings.desc.forward.traffic_retention_max_age_hours";
    case "forward.traffic_sample_interval_s":
      return "settings.desc.forward.traffic_sample_interval_s";
    case "diagnostics.log_tail_lines":
      return "settings.desc.diagnostics.log_tail_lines";
    case "proxy.default_credential_ref":
      return "settings.desc.proxy.default_credential_ref";
    default:
      return null;
  }
}
