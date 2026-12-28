import { describe, expect, it } from "vitest";
import { emptyHostForm } from "./hostForm";
import {
  buildCredentialSecret,
  emptyWizardAuth,
  formatSshTarget,
  parseSshTarget,
  validateWizardAuthStep,
  validateWizardStep,
} from "./hostWizard";

describe("parseSshTarget", () => {
  it("splits user@host:port into username, hostname and port", () => {
    expect(parseSshTarget("  deploy@example.com:2222 ")).toMatchObject({
      username: "deploy",
      hostname: "example.com",
      port: "2222",
      hasUsername: true,
      hasPort: true,
      valid: true,
      error: null,
    });
  });

  it("supports host-only, host:port, ssh:// and bracketed IPv6 forms", () => {
    expect(parseSshTarget("deploy@example.com")).toMatchObject({
      username: "deploy",
      hostname: "example.com",
      port: "",
      hasPort: false,
      valid: true,
    });
    expect(parseSshTarget("example.com:2200")).toMatchObject({
      username: "",
      hostname: "example.com",
      port: "2200",
      hasUsername: false,
      valid: true,
    });
    expect(parseSshTarget("ssh://deploy@example.com:2200")).toMatchObject({
      username: "deploy",
      hostname: "example.com",
      port: "2200",
      valid: true,
    });
    expect(parseSshTarget("deploy@[2001:db8::1]:2222")).toMatchObject({
      username: "deploy",
      hostname: "2001:db8::1",
      port: "2222",
      valid: true,
    });
    expect(parseSshTarget("deploy@2001:db8::1")).toMatchObject({
      hostname: "2001:db8::1",
      hasPort: false,
      valid: true,
    });
  });

  it("reports invalid ports, empty hosts, bad usernames and empty input", () => {
    expect(parseSshTarget("")).toMatchObject({ valid: false, error: "empty" });
    expect(parseSshTarget("deploy@example.com:70000")).toMatchObject({
      valid: false,
      error: "invalidPort",
    });
    expect(parseSshTarget("deploy@example.com:abc")).toMatchObject({
      valid: false,
      error: "invalidPort",
    });
    expect(parseSshTarget("deploy@:22")).toMatchObject({
      valid: false,
      error: "invalidHostname",
    });
    expect(parseSshTarget("deploy@@example.com")).toMatchObject({
      valid: false,
      error: "invalidUsername",
    });
  });

  it("formats IPv6 targets with brackets", () => {
    expect(formatSshTarget("deploy", "example.com", "22")).toBe(
      "deploy@example.com:22",
    );
    expect(formatSshTarget("deploy", "2001:db8::1", "2222")).toBe(
      "deploy@[2001:db8::1]:2222",
    );
    expect(formatSshTarget("", "", "22")).toBe("");
  });
});

describe("wizard step validation", () => {
  it("requires name, username, hostname and a valid port on the address step", () => {
    const errors = validateWizardStep("address", emptyHostForm(), emptyWizardAuth());
    expect(errors.name).toBe("validation.required");
    expect(errors.username).toBe("validation.required");
    expect(errors.hostname).toBe("validation.required");
    expect(errors.port).toBeUndefined();
  });

  it("accepts a parsed address and validates authentication modes", () => {
    const form = emptyHostForm();
    form.name = "prod";
    form.username = "deploy";
    form.hostname = "example.com";
    form.port = "2222";
    expect(validateWizardStep("address", form, emptyWizardAuth())).toEqual({});

    const auth = emptyWizardAuth();
    auth.mode = "existing";
    expect(validateWizardAuthStep(auth)).toMatchObject({
      existingCredentialId: "hostWizard.existingRequired",
    });
    expect(
      validateWizardAuthStep(
        { ...auth, existingCredentialId: "cred_missing" },
        ["cred_existing"],
      ),
    ).toMatchObject({
      existingCredentialId: "hostWizard.existingRequired",
    });

    expect(
      validateWizardAuthStep({
        ...emptyWizardAuth(),
        mode: "password",
        password: "",
        label: "prod 密码",
      }),
    ).toMatchObject({ password: "hostWizard.passwordRequired" });
    expect(
      validateWizardAuthStep({
        ...emptyWizardAuth(),
        mode: "password",
        password: "secret",
        label: "",
      }),
    ).toMatchObject({ label: "hostWizard.labelRequired" });
    expect(
      validateWizardAuthStep({
        ...emptyWizardAuth(),
        mode: "password",
        password: "secret",
        label: "prod 密码",
      }),
    ).toEqual({});

    expect(
      validateWizardAuthStep({
        ...emptyWizardAuth(),
        mode: "privateKey",
        privateKey: "   ",
        label: "prod 私钥",
      }),
    ).toMatchObject({ privateKey: "hostWizard.privateKeyRequired" });
    expect(
      validateWizardAuthStep({
        ...emptyWizardAuth(),
        mode: "privateKey",
        privateKey: "-----BEGIN OPENSSH PRIVATE KEY-----",
        label: "prod 私钥",
      }),
    ).toEqual({});
  });

  it("validates advanced fields before entering the confirmation step", () => {
    const form = emptyHostForm();
    form.name = "prod";
    form.username = "deploy";
    form.hostname = "example.com";
    form.port = "2222";
    form.connectTimeoutMs = "1";
    const errors = validateWizardStep("confirm", form, emptyWizardAuth());
    expect(errors.connectTimeoutMs).toBe("validation.connectTimeout");
  });
});

describe("credential secret encoding", () => {
  it("keeps passwords raw and wraps passphrase-protected keys as JSON", () => {
    expect(buildCredentialSecret("password", "p@ss word")).toBe("p@ss word");
    expect(
      buildCredentialSecret("privateKey", "-----BEGIN KEY-----", ""),
    ).toBe("-----BEGIN KEY-----");
    expect(
      buildCredentialSecret("privateKey", "-----BEGIN KEY-----", "pass"),
    ).toBe(
      JSON.stringify({
        private_key: "-----BEGIN KEY-----",
        passphrase: "pass",
      }),
    );
  });
});
