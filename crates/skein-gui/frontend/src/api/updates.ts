import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntime, normalizeSkeinError } from "./client";

export interface UpdateConfig {
  enabled: boolean;
  manifest_source: string;
  signature_source: string;
  public_key_path: string;
  ca_cert_path: string;
  check_on_startup: boolean;
}

export interface UpdateAsset {
  name: string;
  platform: string;
  arch: string;
  kind: string;
  size: number;
  sha256: string;
  source: string;
  downloaded_path?: string | null;
  verified: boolean;
}

export interface UpdateCheckResponse {
  enabled: boolean;
  current_version: string;
  available: boolean;
  version?: string | null;
  min_version?: string | null;
  notes_url?: string | null;
  asset?: UpdateAsset | null;
  signature_verified: boolean;
  public_key_fingerprint?: string | null;
  message: string;
  checked_at: string;
}

export interface UpdateDownloadResponse {
  release: UpdateCheckResponse;
  artifact_path: string;
  manifest_path: string;
  verified: boolean;
}

export interface UpdateInstallRequest {
  version: string;
  asset_name: string;
  confirm: boolean;
}

export interface UpdateInstallResponse {
  launched: boolean;
  manual_required: boolean;
  installer_path: string;
  message: string;
}

async function invokeUpdate<T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  if (!isTauriRuntime()) {
    throw {
      code: "unavailable",
      message: "Skein desktop shell is required for updates.",
      retryable: true,
    };
  }
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw normalizeSkeinError(error);
  }
}

export const updateApi = {
  getConfig: (): Promise<UpdateConfig> =>
    invokeUpdate<UpdateConfig>("update_config_get"),
  setConfig: (config: UpdateConfig): Promise<UpdateConfig> =>
    invokeUpdate<UpdateConfig>("update_config_set", { config }),
  check: (): Promise<UpdateCheckResponse> =>
    invokeUpdate<UpdateCheckResponse>("update_check"),
  download: (): Promise<UpdateDownloadResponse> =>
    invokeUpdate<UpdateDownloadResponse>("update_download"),
  install: (request: UpdateInstallRequest): Promise<UpdateInstallResponse> =>
    invokeUpdate<UpdateInstallResponse>("update_install", { request }),
};
