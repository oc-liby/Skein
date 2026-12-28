import { describe, expect, it } from "vitest";
import {
  formatServiceTarget,
  parseServiceProxies,
  parseServiceProxy,
} from "./serviceProxy";

describe("service proxy configuration", () => {
  it("parses short and explicit 127.0.0.1 specs", () => {
    expect(parseServiceProxy("tcp:8080=8080")).toEqual({
      protocol: "tcp",
      virtual_port: 8080,
      loopback_port: 8080,
      enabled: true,
    });
    expect(parseServiceProxy("UDP:5353=127.0.0.1:5353")).toEqual({
      protocol: "udp",
      virtual_port: 5353,
      loopback_port: 5353,
      enabled: true,
    });
  });

  it("parses multiline lists and rejects duplicates or unsafe targets", () => {
    expect(
      parseServiceProxies("tcp:8080=8080\n\nudp:5353=5353\n"),
    ).toHaveLength(2);
    expect(() => parseServiceProxies("tcp:8080=8080\ntcp:8080=9090")).toThrow(
      /duplicate/,
    );
    expect(() => parseServiceProxy("tcp:8080=192.168.1.10:8080")).toThrow();
    expect(() => parseServiceProxy("tcp:0=8080")).toThrow(/virtual port/);
    expect(() => parseServiceProxy("http:8080=8080")).toThrow();
  });

  it("formats VIP and loopback proxy targets", () => {
    expect(formatServiceTarget("tcp", "10.88.0.2", 22)).toBe(
      "tcp://10.88.0.2:22",
    );
    expect(
      formatServiceTarget("tcp", "10.88.0.2", 8080, {
        mode: "loopback_proxy",
        loopback_port: 8080,
      }),
    ).toBe("tcp://10.88.0.2:8080 -> 127.0.0.1:8080");
  });
});
