import { describe, expect, it } from "vitest";
import type { SftpEntry } from "../api/types";
import {
  entryCanBeDownloaded,
  entryOpensDirectory,
  joinRemotePath,
  localBasename,
  normalizeRemotePath,
  parentRemotePath,
  remoteBreadcrumbs,
  uploadTargetForDirectory,
} from "./fileBrowser";

function entry(type: SftpEntry["type"]): SftpEntry {
  return { name: "item", type, path: "/home/user/item" };
}

describe("remote directory navigation", () => {
  it("normalizes remote paths without resolving parent segments", () => {
    expect(normalizeRemotePath("")).toBe(".");
    expect(normalizeRemotePath("  ")).toBe(".");
    expect(normalizeRemotePath("/")).toBe("/");
    expect(normalizeRemotePath("///home//user/")).toBe("/home/user");
    expect(normalizeRemotePath("logs//today/")).toBe("logs/today");
    expect(normalizeRemotePath("/home/user/../etc")).toBe("/home/user/../etc");
  });

  it("computes parent directories for rooted and relative paths", () => {
    expect(parentRemotePath("/")).toBe("/");
    expect(parentRemotePath("/home")).toBe("/");
    expect(parentRemotePath("/home/user/")).toBe("/home");
    expect(parentRemotePath("logs/today")).toBe("logs");
    expect(parentRemotePath("logs")).toBe(".");
    expect(parentRemotePath(".")).toBe(".");
  });

  it("builds breadcrumb navigation", () => {
    expect(remoteBreadcrumbs("/home/user")).toEqual([
      { label: "/", path: "/" },
      { label: "home", path: "/home" },
      { label: "user", path: "/home/user" },
    ]);
    expect(remoteBreadcrumbs("/")).toEqual([{ label: "/", path: "/" }]);
    expect(remoteBreadcrumbs(".")).toEqual([{ label: ".", path: "." }]);
  });

  it("joins upload targets and extracts local basenames", () => {
    expect(localBasename("C:\\Users\\demo\\report.txt")).toBe("report.txt");
    expect(localBasename("/tmp/archive.tar.gz")).toBe("archive.tar.gz");
    expect(localBasename("file.bin")).toBe("file.bin");
    expect(joinRemotePath("/", "etc")).toBe("/etc");
    expect(joinRemotePath("/home/user", "notes.txt")).toBe("/home/user/notes.txt");
    expect(joinRemotePath(".", "notes.txt")).toBe("notes.txt");
    expect(uploadTargetForDirectory("/srv/app", "C:\\tmp\\config.json")).toBe(
      "/srv/app/config.json",
    );
    expect(uploadTargetForDirectory("/srv/app", "  ")).toBe("");
  });

  it("distinguishes directories from downloadable entries", () => {
    expect(entryOpensDirectory(entry("directory"))).toBe(true);
    expect(entryOpensDirectory(entry("file"))).toBe(false);
    expect(entryCanBeDownloaded(entry("file"))).toBe(true);
    expect(entryCanBeDownloaded(entry("symlink"))).toBe(true);
    expect(entryCanBeDownloaded(entry("directory"))).toBe(false);
  });
});
