import type { UpdateConfig } from "../api/updates";

export type UpdateConfigValidationCode =
  | "sourceRequired"
  | "publicKeyRequired"
  | "caRequired"
  | "httpNotAllowed";

export function validateUpdateConfigDraft(
  config: UpdateConfig,
): UpdateConfigValidationCode | null {
  const source = config.manifest_source.trim();
  const signature = config.signature_source.trim();
  if (
    source.toLowerCase().startsWith("http://") ||
    signature.toLowerCase().startsWith("http://")
  ) {
    return "httpNotAllowed";
  }
  if (!config.enabled) return null;
  if (!source) return "sourceRequired";
  if (!config.public_key_path.trim()) return "publicKeyRequired";
  if (source.toLowerCase().startsWith("https://") && !config.ca_cert_path.trim()) {
    return "caRequired";
  }
  return null;
}

export function updateAssetKindLabel(kind: string): string {
  switch (kind) {
    case "msi":
      return "MSI";
    case "nsis":
      return "NSIS";
    case "dmg":
      return "DMG";
    case "pkg":
      return "PKG";
    case "deb":
      return "DEB";
    case "rpm":
      return "RPM";
    case "zip":
      return "ZIP";
    case "tar.gz":
      return "tar.gz";
    case "appimage":
      return "AppImage";
    default:
      return kind;
  }
}
