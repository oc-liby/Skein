import type { CredentialMetadata } from "../api/types";
import { validateHostForm, type HostFormState } from "./hostForm";

export type ParsedSshTargetError =
  | "empty"
  | "invalidUsername"
  | "invalidHostname"
  | "invalidPort";

export interface ParsedSshTarget {
  raw: string;
  username: string;
  hostname: string;
  port: string;
  hasUsername: boolean;
  hasPort: boolean;
  valid: boolean;
  error: ParsedSshTargetError | null;
}

function emptyParsed(raw: string): ParsedSshTarget {
  return {
    raw,
    username: "",
    hostname: "",
    port: "",
    hasUsername: false,
    hasPort: false,
    valid: false,
    error: "empty",
  };
}

function isValidHostname(hostname: string): boolean {
  return (
    hostname.length > 0 &&
    hostname.length <= 253 &&
    !hostname.includes("://") &&
    !/[\s/\\\u0000-\u001f\u007f]/.test(hostname)
  );
}

/**
 * 解析粘贴的 SSH 目标地址：
 * - deploy@example.com:2222
 * - deploy@example.com（保留空端口，由表单沿用默认 22）
 * - example.com:2222、example.com
 * - deploy@[2001:db8::1]:2222（IPv6 方括号写法）
 */
export function parseSshTarget(raw: string): ParsedSshTarget {
  let value = raw.trim();
  if (!value) return emptyParsed(raw);
  if (value.toLowerCase().startsWith("ssh://")) {
    value = value.slice("ssh://".length);
  }

  const base = { ...emptyParsed(raw), raw };
  let username = "";
  let rest = value;
  const at = rest.lastIndexOf("@");
  if (at >= 0) {
    username = rest.slice(0, at);
    rest = rest.slice(at + 1);
    if (!username || /\s/.test(username) || username.includes("@")) {
      return { ...base, username, error: "invalidUsername" };
    }
  }

  let hostname = "";
  let port = "";
  if (rest.startsWith("[")) {
    const close = rest.indexOf("]");
    if (close < 0) {
      return {
        ...base,
        username,
        hasUsername: Boolean(username),
        error: "invalidHostname",
      };
    }
    hostname = rest.slice(1, close);
    const remainder = rest.slice(close + 1);
    if (remainder) {
      if (!/^:\d+$/.test(remainder)) {
        return {
          ...base,
          username,
          hostname,
          hasUsername: Boolean(username),
          error: "invalidPort",
        };
      }
      port = remainder.slice(1);
    }
  } else {
    const firstColon = rest.indexOf(":");
    const lastColon = rest.lastIndexOf(":");
    if (firstColon >= 0 && firstColon === lastColon) {
      hostname = rest.slice(0, firstColon);
      port = rest.slice(firstColon + 1);
      if (!/^\d+$/.test(port)) {
        return {
          ...base,
          username,
          hostname,
          hasUsername: Boolean(username),
          hasPort: port.length > 0,
          error: "invalidPort",
        };
      }
    } else {
      hostname = rest;
    }
  }

  if (!isValidHostname(hostname)) {
    return {
      ...base,
      username,
      hostname,
      port,
      hasUsername: Boolean(username),
      hasPort: Boolean(port),
      error: "invalidHostname",
    };
  }

  if (port) {
    const portNumber = Number(port);
    if (!Number.isInteger(portNumber) || portNumber < 1 || portNumber > 65_535) {
      return {
        ...base,
        username,
        hostname,
        port,
        hasUsername: Boolean(username),
        hasPort: true,
        error: "invalidPort",
      };
    }
  }

  return {
    raw,
    username,
    hostname,
    port,
    hasUsername: Boolean(username),
    hasPort: Boolean(port),
    valid: true,
    error: null,
  };
}

/**
 * 将已拆分的字段回显为可复制的连接地址；IPv6 主机自动加方括号。
 */
export function formatSshTarget(
  username: string,
  hostname: string,
  port: string,
): string {
  const user = username.trim();
  const host = hostname.trim();
  const portText = port.trim();
  if (!host) return "";
  const bracketed =
    host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  return `${user ? `${user}@` : ""}${bracketed}${portText ? `:${portText}` : ""}`;
}

export const WIZARD_STEPS = ["address", "auth", "confirm"] as const;

export type WizardStep = (typeof WIZARD_STEPS)[number];

export type WizardAuthMode = "none" | "existing" | "password" | "privateKey";

export interface WizardAuthState {
  mode: WizardAuthMode;
  existingCredentialId: string;
  password: string;
  privateKey: string;
  passphrase: string;
  label: string;
}

export function emptyWizardAuth(): WizardAuthState {
  return {
    mode: "none",
    existingCredentialId: "",
    password: "",
    privateKey: "",
    passphrase: "",
    label: "",
  };
}

export function loginCredentials(
  credentials: CredentialMetadata[],
): CredentialMetadata[] {
  return credentials.filter(
    (item) => item.kind === "ssh_password" || item.kind === "ssh_private_key",
  );
}

export function validateWizardAddressStep(
  form: HostFormState,
): Record<string, string> {
  const all = validateHostForm(form);
  const errors: Record<string, string> = {};
  for (const field of ["name", "hostname", "port", "username"]) {
    if (all[field]) errors[field] = all[field];
  }
  return errors;
}

export function validateWizardAuthStep(
  auth: WizardAuthState,
  availableIds?: string[],
): Record<string, string> {
  const errors: Record<string, string> = {};
  if (auth.mode === "existing") {
    if (!auth.existingCredentialId) {
      errors.existingCredentialId = "hostWizard.existingRequired";
    } else if (
      availableIds &&
      !availableIds.includes(auth.existingCredentialId)
    ) {
      errors.existingCredentialId = "hostWizard.existingRequired";
    }
  } else if (auth.mode === "password") {
    if (!auth.password) errors.password = "hostWizard.passwordRequired";
  } else if (auth.mode === "privateKey") {
    if (!auth.privateKey.trim()) {
      errors.privateKey = "hostWizard.privateKeyRequired";
    }
  }

  if (auth.mode === "password" || auth.mode === "privateKey") {
    const label = auth.label.trim();
    if (!label) errors.label = "hostWizard.labelRequired";
    else if ([...label].length > 128) errors.label = "validation.labelTooLong";
  }
  return errors;
}

export function validateWizardStep(
  step: WizardStep,
  form: HostFormState,
  auth: WizardAuthState,
  availableIds?: string[],
): Record<string, string> {
  if (step === "address") return validateWizardAddressStep(form);
  if (step === "auth") {
    return {
      ...validateWizardAddressStep(form),
      ...validateWizardAuthStep(auth, availableIds),
    };
  }
  return {
    ...validateHostForm(form),
    ...validateWizardAuthStep(auth, availableIds),
  };
}

/**
 * 私钥口令通过 JSON envelope 随私钥一起写入单向保险库，与 daemon 解析契约一致。
 */
export function buildCredentialSecret(
  mode: "password" | "privateKey",
  secret: string,
  passphrase = "",
): string {
  if (mode === "password") return secret;
  if (!passphrase) return secret;
  return JSON.stringify({ private_key: secret, passphrase });
}
