import { describe, expect, it, vi } from "vitest";
import type { SessionReadResult } from "../api/types";
import { SessionOutputTracker } from "./sessionOutput";

function page(
  offset: number,
  nextOffset: number,
  data: string,
  truncated = false,
): SessionReadResult {
  return {
    session_id: "ses_0123456789abcdef0123456789abcdef",
    offset,
    next_offset: nextOffset,
    oldest_offset: 0,
    latest_offset: nextOffset,
    data,
    bytes: data.length,
    encoding: "utf-8",
    truncated,
  };
}

describe("SessionOutputTracker", () => {
  it("backfills through session.read and advances offsets", async () => {
    const write = vi.fn();
    const read = vi
      .fn()
      .mockResolvedValueOnce(page(0, 5, "hello", false));
    const tracker = new SessionOutputTracker({
      sessionId: "ses_0123456789abcdef0123456789abcdef",
      write,
      read,
    });

    await tracker.recover();
    expect(write).toHaveBeenCalledWith("hello");
    expect(tracker.currentOffset).toBe(5);
    expect(read).toHaveBeenCalledWith({
      id: "ses_0123456789abcdef0123456789abcdef",
      offset: null,
      max_bytes: 256 * 1024,
    });
  });

  it("writes contiguous live chunks and skips duplicates", async () => {
    const write = vi.fn();
    const tracker = new SessionOutputTracker({
      sessionId: "ses_0123456789abcdef0123456789abcdef",
      write,
      read: vi.fn().mockResolvedValue(page(0, 5, "hello")),
    });
    await tracker.recover();
    tracker.onOutput({
      session_id: "ses_0123456789abcdef0123456789abcdef",
      seq: 2,
      offset: 5,
      bytes: 3,
      encoding: "utf-8",
      data: "!!!",
    });
    tracker.onOutput({
      session_id: "ses_0123456789abcdef0123456789abcdef",
      seq: 2,
      offset: 5,
      bytes: 3,
      encoding: "utf-8",
      data: "!!!",
    });
    expect(write).toHaveBeenCalledTimes(2);
    expect(write).toHaveBeenLastCalledWith("!!!");
    expect(tracker.currentOffset).toBe(8);
  });

  it("uses read compensation when a live offset gap is detected", async () => {
    const write = vi.fn();
    const read = vi
      .fn()
      .mockResolvedValueOnce(page(0, 4, "init"))
      .mockResolvedValueOnce(page(4, 8, "MISS"));
    const tracker = new SessionOutputTracker({
      sessionId: "ses_0123456789abcdef0123456789abcdef",
      write,
      read,
    });
    await tracker.recover();
    tracker.onOutput({
      session_id: "ses_0123456789abcdef0123456789abcdef",
      seq: 5,
      offset: 8,
      bytes: 2,
      encoding: "utf-8",
      data: "OK",
    });
    await vi.waitFor(() => {
      expect(tracker.isRecovering).toBe(false);
      expect(tracker.queuedEvents).toBe(0);
    });
    expect(read).toHaveBeenLastCalledWith({
      id: "ses_0123456789abcdef0123456789abcdef",
      offset: 4,
      max_bytes: 256 * 1024,
    });
    expect(write).toHaveBeenCalledWith("MISS");
    expect(write).toHaveBeenCalledWith("OK");
    expect(tracker.currentOffset).toBe(10);
  });

  it("recovers from ring-buffer conflict by reading the oldest retained offset", async () => {
    const write = vi.fn();
    const read = vi
      .fn()
      .mockRejectedValueOnce({
        code: "conflict",
        details: { oldest_offset: 10, latest_offset: 13 },
      })
      .mockResolvedValueOnce({
        ...page(10, 13, "new"),
        oldest_offset: 10,
        latest_offset: 13,
      });
    const tracker = new SessionOutputTracker({
      sessionId: "ses_0123456789abcdef0123456789abcdef",
      write,
      read,
    });
    await tracker.recover();
    expect(read).toHaveBeenLastCalledWith({
      id: "ses_0123456789abcdef0123456789abcdef",
      offset: 10,
      max_bytes: 256 * 1024,
    });
    expect(write).toHaveBeenCalledWith("new");
    expect(tracker.currentOffset).toBe(13);
  });
});
