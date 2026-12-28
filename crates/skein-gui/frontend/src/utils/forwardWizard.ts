import type {
  ForwardProtocol,
  ForwardView,
  ServiceSpec,
  TargetPolicy,
} from "../api/types";

export interface CommonServicePreset {
  id: "web" | "ssh" | "rdp";
  port: number;
  labelKey: "forward.presetWeb" | "forward.presetSsh" | "forward.presetRdp";
}

export const COMMON_SERVICE_PRESETS: CommonServicePreset[] = [
  { id: "web", port: 8080, labelKey: "forward.presetWeb" },
  { id: "ssh", port: 22, labelKey: "forward.presetSsh" },
  { id: "rdp", port: 3389, labelKey: "forward.presetRdp" },
];

export function isValidPort(value: number): boolean {
  return Number.isInteger(value) && value >= 1 && value <= 65_535;
}

function preferredLocalPort(remotePort: number): number {
  if (remotePort === 22) return 2222;
  if (remotePort < 1024) return Math.min(65_535, remotePort + 8000);
  return remotePort;
}

export function localPortInUse(
  localPort: number,
  forwards: Array<{ id?: string; local_port: number }>,
  ignoreForwardId?: string,
): boolean {
  return forwards.some(
    (forward) =>
      forward.local_port === localPort &&
      (ignoreForwardId === undefined || forward.id !== ignoreForwardId),
  );
}

export function suggestLocalPort(
  remotePort: number,
  forwards: Array<{ local_port: number }>,
): number {
  if (!isValidPort(remotePort)) return 8080;
  const preferred = preferredLocalPort(remotePort);
  const occupied = new Set(forwards.map((forward) => forward.local_port));
  let candidate = preferred;
  for (let attempt = 0; attempt < 65_536; attempt += 1) {
    if (candidate >= 1024 && !occupied.has(candidate)) {
      return candidate;
    }
    candidate = candidate >= 65_535 ? 1024 : candidate + 1;
  }
  return preferred;
}

export function findReusableService(
  services: ServiceSpec[],
  target: {
    networkId: string;
    nodeId: string;
    protocol: ForwardProtocol;
    remoteVirtualIp: string;
    remotePort: number;
  },
): ServiceSpec | null {
  return (
    services.find(
      (service) =>
        service.network_id === target.networkId &&
        service.node_id === target.nodeId &&
        service.protocol === target.protocol &&
        service.remote_virtual_ip === target.remoteVirtualIp &&
        service.remote_port === target.remotePort &&
        (service.target_binding?.mode ?? "virtual_ip") === "virtual_ip",
    ) ?? null
  );
}

export function uniqueName(base: string, existing: string[]): string {
  const clean = base.trim() || "forward";
  if (!existing.includes(clean)) return clean;
  let index = 2;
  while (existing.includes(`${clean}-${index}`)) {
    index += 1;
  }
  return `${clean}-${index}`;
}

export function emptyTargetPolicy(): TargetPolicy {
  return {
    allowed_cidrs: [],
    denied_cidrs: [],
    allowed_ports: [],
    denied_ports: [],
  };
}

export function formatForwardLocalAddress(
  forward: Pick<ForwardView, "bind_address" | "local_port">,
): string {
  return `${forward.bind_address}:${forward.local_port}`;
}

export function formatForwardTarget(
  forward: Pick<ForwardView, "remote_virtual_ip" | "remote_port">,
): string {
  return `${forward.remote_virtual_ip}:${forward.remote_port}`;
}
