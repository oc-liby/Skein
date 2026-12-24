import { describe, expect, it } from "vitest";
import {
  coerceSettingValue,
  displaySettingValue,
  editorValueFor,
  settingSchema,
} from "./settings";
import { nextThemePreference, resolveTheme } from "./theme";

describe("settings coercion", () => {
  it("validates integer ranges", () => {
    expect(coerceSettingValue("transfer.chunk_size_bytes", "65536")).toEqual({
      ok: true,
      value: 65_536,
    });
    const tooSmall = coerceSettingValue("transfer.chunk_size_bytes", "10");
    expect(tooSmall.ok).toBe(false);
    if (!tooSmall.ok) {
      expect(tooSmall.error).toEqual({
        key: "validation.tooSmall",
        vars: { min: 4096 },
      });
    }
    expect(coerceSettingValue("transfer.chunk_size_bytes", "abc").ok).toBe(false);
  });

  it("validates enums, booleans and credential references", () => {
    expect(coerceSettingValue("transfer.verify_mode", "sha256")).toEqual({
      ok: true,
      value: "sha256",
    });
    expect(coerceSettingValue("transfer.verify_mode", "md5").ok).toBe(false);
    expect(
      coerceSettingValue(
        "proxy.default_credential_ref",
        "cred_0123456789abcdef0123456789abcdef",
      ),
    ).toEqual({
      ok: true,
      value: "cred_0123456789abcdef0123456789abcdef",
    });
    expect(coerceSettingValue("proxy.default_credential_ref", "plain").ok).toBe(false);
    expect(coerceSettingValue("events.retention_max_rows", "").ok).toBe(false);
  });

  it("exposes known schemas and display helpers", () => {
    expect(settingSchema("transfer.verify_mode").kind).toBe("verify_mode");
    expect(settingSchema("unknown.key").kind).toBe("json_or_string");
    expect(displaySettingValue(null)).toBe("null");
    expect(
      editorValueFor({
        key: "events.retention_max_rows",
        value: 1000,
        default_value: 1000,
        is_default: true,
        sensitive: false,
        description: "x",
      }),
    ).toBe("1000");
  });
});

describe("theme resolution", () => {
  it("resolves system and explicit themes", () => {
    expect(resolveTheme("system", true)).toBe("dark");
    expect(resolveTheme("system", false)).toBe("light");
    expect(resolveTheme("light", true)).toBe("light");
    expect(resolveTheme("dark", false)).toBe("dark");
  });

  it("cycles system -> light -> dark -> system", () => {
    expect(nextThemePreference("system")).toBe("light");
    expect(nextThemePreference("light")).toBe("dark");
    expect(nextThemePreference("dark")).toBe("system");
  });
});
