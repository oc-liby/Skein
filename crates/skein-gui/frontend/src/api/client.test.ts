import { describe, expect, it } from "vitest";
import {
  getDaemonControlStatus,
  setAutostart,
  startDaemon,
} from "./client";

describe("desktop daemon lifecycle commands outside Tauri", () => {
  it("return structured unavailable errors instead of touching a browser host", async () => {
    await expect(startDaemon()).rejects.toMatchObject({
      code: "unavailable",
      retryable: true,
    });
    await expect(getDaemonControlStatus()).rejects.toMatchObject({
      code: "unavailable",
      retryable: true,
    });
    await expect(setAutostart(true)).rejects.toMatchObject({
      code: "unavailable",
      retryable: true,
    });
  });
});
