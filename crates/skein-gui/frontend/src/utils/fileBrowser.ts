import type { SftpEntry } from "../api/types";

export interface RemoteBreadcrumb {
  label: string;
  path: string;
}

export function normalizeRemotePath(path: string): string {
  const trimmed = path.trim();
  if (!trimmed || trimmed === ".") return ".";
  const absolute = trimmed.startsWith("/");
  const segments = trimmed
    .split("/")
    .filter((segment) => segment.length > 0 && segment !== ".");
  if (absolute) {
    return segments.length > 0 ? `/${segments.join("/")}` : "/";
  }
  return segments.length > 0 ? segments.join("/") : ".";
}

export function parentRemotePath(path: string): string {
  const normalized = normalizeRemotePath(path);
  if (normalized === "." || normalized === "/") return normalized;
  if (!normalized.startsWith("/")) {
    const index = normalized.lastIndexOf("/");
    return index <= 0 ? "." : normalized.slice(0, index);
  }
  const index = normalized.lastIndexOf("/");
  return index <= 0 ? "/" : normalized.slice(0, index);
}

export function joinRemotePath(directory: string, name: string): string {
  const cleanName = name.trim();
  if (cleanName.startsWith("/")) return normalizeRemotePath(cleanName);
  const normalized = normalizeRemotePath(directory);
  if (!cleanName) return normalized;
  if (normalized === "." || normalized === "") return cleanName;
  if (normalized === "/") return `/${cleanName}`;
  return `${normalized}/${cleanName}`;
}

export function localBasename(path: string): string {
  const trimmed = path.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  const index = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return index >= 0 ? trimmed.slice(index + 1) : trimmed;
}

export function remoteBreadcrumbs(path: string): RemoteBreadcrumb[] {
  const normalized = normalizeRemotePath(path);
  if (!normalized.startsWith("/")) {
    return [{ label: normalized, path: normalized }];
  }
  const crumbs: RemoteBreadcrumb[] = [{ label: "/", path: "/" }];
  const segments = normalized.split("/").filter(Boolean);
  let current = "";
  for (const segment of segments) {
    current = `${current}/${segment}`;
    crumbs.push({ label: segment, path: current });
  }
  return crumbs;
}

export function entryOpensDirectory(entry: SftpEntry): boolean {
  return entry.type === "directory";
}

export function entryCanBeDownloaded(entry: SftpEntry): boolean {
  return entry.type !== "directory";
}

export function uploadTargetForDirectory(directory: string, localPath: string): string {
  const name = localBasename(localPath);
  return name ? joinRemotePath(directory, name) : "";
}
