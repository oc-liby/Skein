import { describe, expect, it } from "vitest";
import { validateUpdateConfigDraft } from "./update";

const base = {
  enabled: true,
  manifest_source: "update-manifest.json",
  signature_source: "",
  public_key_path: "update-public-key.pem",
  ca_cert_path: "",
  check_on_startup: false,
};

describe("update config draft validation", () => {
  it("allows disabled empty defaults", () => {
    expect(
      validateUpdateConfigDraft({
        ...base,
        enabled: false,
        manifest_source: "",
        public_key_path: "",
      }),
    ).toBeNull();
  });

  it("requires source and public key when enabled", () => {
    expect(
      validateUpdateConfigDraft({ ...base, manifest_source: "" }),
    ).toBe("sourceRequired");
    expect(
      validateUpdateConfigDraft({ ...base, public_key_path: "" }),
    ).toBe("publicKeyRequired");
  });

  it("requires an explicit CA for HTTPS and rejects plain HTTP", () => {
    expect(
      validateUpdateConfigDraft({
        ...base,
        manifest_source: "https://updates.example.test/manifest.json",
      }),
    ).toBe("caRequired");
    expect(
      validateUpdateConfigDraft({
        ...base,
        manifest_source: "https://updates.example.test/manifest.json",
        ca_cert_path: "ca.pem",
      }),
    ).toBeNull();
    expect(
      validateUpdateConfigDraft({
        ...base,
        manifest_source: "http://updates.example.test/manifest.json",
      }),
    ).toBe("httpNotAllowed");
  });
});
