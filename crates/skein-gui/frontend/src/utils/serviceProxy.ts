import type {
  ForwardProtocol,
  LoopbackServiceProxy,
  ServiceTargetBinding,
} from "../api/types";

function parsePort(raw: string, label: string): number {
  const port = Number(raw);
  if (!Number.isInteger(port) || port < 1 || port > 65_535) {
    throw new Error(`${label} must be between 1 and 65535`);
  }
  return port;
}

export function parseServiceProxy(raw: string): LoopbackServiceProxy {
  const match = /^(tcp|udp):(\d+)=(?:(127\.0\.0\.1):)?(\d+)$/i.exec(raw.trim());
  if (!match) {
    throw new Error(
      "service proxy must use tcp:<virtual_port>=<loopback_port> or tcp:<virtual_port>=127.0.0.1:<loopback_port>",
    );
  }
  return {
    protocol: match[1].toLowerCase() as ForwardProtocol,
    virtual_port: parsePort(match[2], "virtual port"),
    loopback_port: parsePort(match[4], "loopback port"),
    enabled: true,
  };
}

export function parseServiceProxies(input: string): LoopbackServiceProxy[] {
  const lines = input
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  const proxies = lines.map(parseServiceProxy);
  const seen = new Set<string>();
  for (const proxy of proxies) {
    const key = `${proxy.protocol}:${proxy.virtual_port}`;
    if (seen.has(key)) {
      throw new Error(`duplicate service proxy ${key}`);
    }
    seen.add(key);
  }
  return proxies;
}

export function formatServiceTarget(
  protocol: string,
  remoteVirtualIp: string,
  remotePort: number,
  binding?: ServiceTargetBinding | null,
): string {
  if (binding?.mode === "loopback_proxy") {
    return `${protocol}://${remoteVirtualIp}:${remotePort} -> 127.0.0.1:${binding.loopback_port}`;
  }
  return `${protocol}://${remoteVirtualIp}:${remotePort}`;
}
