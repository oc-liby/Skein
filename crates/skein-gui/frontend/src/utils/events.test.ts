import { describe, expect, it } from "vitest";
import type { EventEnvelope } from "../api/types";
import {
  extractOperation,
  extractSession,
  extractSftpProgress,
  mergeEventFeed,
  payloadObject,
  upsertById,
} from "./events";

function event(seq: number, topic: string, payload: unknown): EventEnvelope {
  return {
    seq,
    id: `evt_${seq}`,
    ts: "2026-01-01T00:00:00Z",
    topic,
    payload,
  };
}

describe("event helpers", () => {
  it("merges durable events by id, sorts by cursor, and drops ephemeral", () => {
    const current = [event(1, "host.created", {}), event(3, "host.updated", {})];
    const incoming = [
      event(2, "host.updated", {}),
      event(3, "host.updated", {}),
      { ...event(4, "session.output", {}), ephemeral: true },
    ];
    const merged = mergeEventFeed(current, incoming, 10);
    expect(merged.map((item) => item.seq)).toEqual([1, 2, 3]);
  });

  it("extracts operation, session and sftp payloads", () => {
    const op = { id: "op_1", kind: "exec", status: "running" };
    const session = { id: "ses_1", status: "connected" };
    expect(extractOperation(event(1, "operation.updated", { operation: op }))).toEqual(op);
    expect(extractSession(event(2, "session.status", { session }))).toEqual(session);
    expect(
      extractSftpProgress(
        event(3, "sftp.progress", {
          operation_id: "op_1",
          percent: 50,
          transferred_bytes: 5,
          total_bytes: 10,
        }),
      ),
    ).toMatchObject({ operation_id: "op_1", percent: 50 });
    expect(extractOperation(event(4, "host.created", {}))).toBeNull();
  });

  it("upserts by id and returns empty object for scalar payloads", () => {
    expect(upsertById([{ id: "a", value: 1 }], { id: "a", value: 2 })).toEqual([
      { id: "a", value: 2 },
    ]);
    expect(upsertById([{ id: "a", value: 1 }], { id: "b", value: 2 })).toHaveLength(2);
    expect(payloadObject("text")).toEqual({});
  });
});
