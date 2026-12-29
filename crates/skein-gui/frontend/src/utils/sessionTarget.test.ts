import { describe, expect, it } from "vitest";
import {
  DEFAULT_LOCAL_SESSION,
  defaultLocalSessionParams,
  isLiveLocalSession,
  isLocalSession,
  localShellLabel,
  sessionTargetLabel,
} from "./sessionTarget";

describe("session target helpers", () => {
  it("renders local sessions with their shell instead of an SSH address", () => {
    const local = {
      kind: "local" as const,
      shell: "powershell.exe",
      username: "liuws",
      hostname: "localhost",
      port: 0,
    };
    expect(isLocalSession(local)).toBe(true);
    expect(sessionTargetLabel(local)).toBe("local:powershell.exe");
    expect(localShellLabel(local.shell)).toBe("powershell.exe");
    expect(localShellLabel("  ")).toBe("local");
  });

  it("keeps SSH sessions formatted as user@host:port", () => {
    const ssh = {
      kind: "ssh" as const,
      shell: null,
      username: "root",
      hostname: "example.test",
      port: 2222,
    };
    expect(isLocalSession(ssh)).toBe(false);
    expect(sessionTargetLabel(ssh)).toBe("root@example.test:2222");
  });

  it("builds the shared default local-session request and detects live local sessions", () => {
    expect(defaultLocalSessionParams()).toEqual({
      kind: "local",
      ...DEFAULT_LOCAL_SESSION,
    });
    expect(
      isLiveLocalSession({ kind: "local", status: "connected" }),
    ).toBe(true);
    expect(
      isLiveLocalSession({ kind: "local", status: "closed" }),
    ).toBe(false);
    expect(
      isLiveLocalSession({ kind: "ssh", status: "connected" }),
    ).toBe(false);
  });
});
