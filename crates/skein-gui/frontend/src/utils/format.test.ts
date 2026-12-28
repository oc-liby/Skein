import { describe, expect, it } from "vitest";
import {
  formatBytes,
  formatDuration,
  formatPercent,
  formatUptime,
  shortId,
  truncate,
} from "./format";

describe("format utilities", () => {
  it("formats binary byte sizes", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1536)).toBe("1.50 KB");
    expect(formatBytes(512 * 1024)).toBe("512 KB");
    expect(formatBytes(2 * 1024 * 1024)).toBe("2.00 MB");
    expect(formatBytes(null)).toBe("—");
  });

  it("formats durations and uptime", () => {
    expect(formatDuration(340)).toBe("340 ms");
    expect(formatDuration(1_500)).toBe("1.5 s");
    expect(formatDuration(125_000)).toBe("2m 5s");
    expect(formatUptime(90)).toBe("1m 30s");
    expect(formatUptime(90_061)).toBe("1d 1h 1m");
  });

  it("formats ratios and identifiers", () => {
    expect(formatPercent(0.456, 1)).toBe("45.6%");
    expect(formatPercent(2)).toBe("100%");
    expect(formatPercent(null)).toBe("—");
    expect(shortId("host_0123456789abcdef", 6)).toBe("host_012345…");
    expect(shortId("short", 6)).toBe("short");
    expect(truncate("abcdefghij", 6)).toBe("abcde…");
  });
});
