import { afterEach, describe, expect, it, vi } from "vitest";
import { sessionOutputHub } from "./sessionOutputHub";

describe("sessionOutputHub", () => {
  afterEach(() => sessionOutputHub.clearForTests());

  it("routes output only to the matching session and supports unsubscribe", () => {
    const first = vi.fn();
    const second = vi.fn();
    const unsubscribe = sessionOutputHub.subscribe("ses_a", first);
    sessionOutputHub.subscribe("ses_b", second);
    const payload = {
      session_id: "ses_a",
      seq: 1,
      offset: 0,
      bytes: 2,
      encoding: "utf-8",
      data: "ok",
    };
    sessionOutputHub.emit(payload);
    expect(first).toHaveBeenCalledWith(payload);
    expect(second).not.toHaveBeenCalled();
    unsubscribe();
    sessionOutputHub.emit(payload);
    expect(first).toHaveBeenCalledTimes(1);
  });
});
