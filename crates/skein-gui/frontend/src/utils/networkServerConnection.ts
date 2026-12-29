import { daemonApi } from "../api/daemon";
import type {
  NetworkServer,
  NetworkServerNodesParams,
  NetworkTestParams,
  NetworkTestResult,
} from "../api/types";

export interface NetworkServerConnectionMessages {
  missingAdmin: string;
  testFailed: string;
}

export function hasNetworkServerAdminCredentials(
  server: NetworkServer,
): boolean {
  return Boolean(
    server.admin_url?.trim() &&
      server.admin_cert_file?.trim() &&
      server.admin_key_file?.trim() &&
      server.admin_ca_file?.trim() &&
      server.network_id?.trim(),
  );
}

export function networkServerTestParams(
  server: NetworkServer,
): NetworkTestParams {
  return {
    coordination_url: server.coordination_url.trim(),
    relay_url: server.relay_url?.trim() || null,
    failover_coordination_urls: server.failover_coordination_urls,
    failover_relay_urls: server.failover_relay_urls,
    ca_file: server.ca_file?.trim() || null,
    network_id: server.network_id?.trim() || null,
  };
}

export function networkServerAdminParams(
  server: NetworkServer,
): NetworkServerNodesParams {
  return {
    server_url: server.admin_url?.trim() ?? "",
    admin_cert_file: server.admin_cert_file?.trim() ?? "",
    admin_key_file: server.admin_key_file?.trim() ?? "",
    admin_ca_file: server.admin_ca_file?.trim() ?? "",
    network_id: server.network_id?.trim() ?? "",
  };
}

export async function verifyNetworkServerConnection(
  server: NetworkServer,
  messages: NetworkServerConnectionMessages,
): Promise<NetworkTestResult> {
  const test = await daemonApi.networkTest(networkServerTestParams(server));
  if (!test.ok) {
    throw new Error(messages.testFailed);
  }
  if (!hasNetworkServerAdminCredentials(server)) {
    throw new Error(messages.missingAdmin);
  }
  await daemonApi.networkServerNodes(networkServerAdminParams(server));
  return test;
}
