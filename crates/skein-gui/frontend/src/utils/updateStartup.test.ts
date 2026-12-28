import { beforeEach, describe, expect, it, vi } from "vitest";
import type { UpdateCheckResponse } from "../api/updates";
import {
  resetStartupUpdateGuardForTests,
  runStartupUpdateCheck,
} from "./updateStartup";

const checked = {
  enabled: true,
  current_version: "0.1.0",
  available: false,
  message: "ok",
  checked_at: "2026-12-27T00:00:00Z",
  signature_verified: true,
} as UpdateCheckResponse;

describe("startup update check", () => {
  beforeEach(() => {
    resetStartupUpdateGuardForTests();
  });

  it("does nothing when disabled", async () => {
    const check = vi.fn();
    const outcome = await runStartupUpdateCheck({
      getConfig: async () => ({ enabled: false, check_on_startup: true }),
      check,
    });
    expect(outcome.ran).toBe(false);
    expect(check).not.toHaveBeenCalled();
  });

  it("does nothing unless check_on_startup is enabled", async () => {
    const check = vi.fn();
    await runStartupUpdateCheck({
      getConfig: async () => ({ enabled: true, check_on_startup: false }),
      check,
    });
    expect(check).not.toHaveBeenCalled();
  });

  it("checks once per launch even when called again", async () => {
    const check = vi.fn(async () => checked);
    const api = {
      getConfig: async () => ({ enabled: true, check_on_startup: true }),
      check,
    };
    const first = await runStartupUpdateCheck(api);
    const second = await runStartupUpdateCheck(api);
    expect(first.ran).toBe(true);
    expect(first.result).toEqual(checked);
    expect(second).toBe(first);
    expect(check).toHaveBeenCalledTimes(1);
  });

  it("captures startup check failures without retrying", async () => {
    const error = new Error("offline");
    const check = vi.fn(async () => {
      throw error;
    });
    const api = {
      getConfig: async () => ({ enabled: true, check_on_startup: true }),
      check,
    };
    const first = await runStartupUpdateCheck(api);
    expect(first.ran).toBe(true);
    expect(first.result).toBeNull();
    expect(first.error).toBe(error);
    await runStartupUpdateCheck(api);
    expect(check).toHaveBeenCalledTimes(1);
  });
});
