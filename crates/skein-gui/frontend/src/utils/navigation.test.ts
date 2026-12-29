import { describe, expect, it } from "vitest";
import {
  PRIMARY_VIEWS,
  SYSTEM_VIEWS,
  WORKSPACE_VIEWS,
  locationStorageValue,
  resolveNavigation,
  resolveStoredLocation,
} from "./navigation";

describe("navigation model", () => {
  it("keeps six primary entries with settings in the system group", () => {
    expect(PRIMARY_VIEWS).toEqual([
      "overview",
      "hosts",
      "network",
      "forward",
      "remote",
      "settings",
    ]);
    expect(WORKSPACE_VIEWS).toEqual([
      "overview",
      "hosts",
      "network",
      "forward",
      "remote",
    ]);
    expect(SYSTEM_VIEWS).toEqual(["settings"]);
  });

  it("maps legacy stored views onto the new primary views and sub-sections", () => {
    expect(resolveStoredLocation("sessions")).toEqual({
      view: "hosts",
      hostsSection: "list",
      settingsSection: "settings",
    });
    expect(resolveStoredLocation("files")).toEqual({
      view: "hosts",
      hostsSection: "list",
      settingsSection: "settings",
    });
    expect(resolveStoredLocation("operations")).toEqual({
      view: "settings",
      hostsSection: "list",
      settingsSection: "operations",
    });
    expect(resolveStoredLocation("remote")).toEqual({
      view: "remote",
      hostsSection: "list",
      settingsSection: "settings",
    });
    expect(resolveStoredLocation("credentials")).toEqual({
      view: "settings",
      hostsSection: "list",
      settingsSection: "credentials",
    });
    expect(resolveStoredLocation("not-a-view")).toEqual({
      view: "hosts",
      hostsSection: "list",
      settingsSection: "settings",
    });
    expect(resolveStoredLocation(null)).toEqual({
      view: "hosts",
      hostsSection: "list",
      settingsSection: "settings",
    });
  });

  it("routes intents to the corresponding SSH or settings sub-section", () => {
    const current = { hostsSection: "list" as const, settingsSection: "updates" as const };
    expect(resolveNavigation("hosts", "sessions", current)).toMatchObject({
      view: "hosts",
      hostsSection: "list",
    });
    expect(resolveNavigation("hosts", "host:host_abc", current)).toMatchObject({
      view: "hosts",
      hostsSection: "list",
    });
    expect(resolveNavigation("hosts", "new-host", current)).toMatchObject({
      view: "hosts",
      hostsSection: "list",
    });
    expect(resolveNavigation("settings", "credentials", current)).toMatchObject({
      view: "settings",
      settingsSection: "credentials",
    });
    expect(resolveNavigation("settings", "events", current)).toMatchObject({
      view: "settings",
      settingsSection: "operations",
    });
    expect(resolveNavigation("settings", "diagnostics", current)).toMatchObject({
      view: "settings",
      settingsSection: "diagnostics",
    });
    expect(resolveNavigation("settings", undefined, current)).toMatchObject({
      view: "settings",
      settingsSection: "settings",
    });
  });

  it("persists virtual sub-view values so reloads stay on the same page", () => {
    expect(
      locationStorageValue({
        view: "hosts",
        hostsSection: "sessions",
        settingsSection: "settings",
      }),
    ).toBe("hosts");
    expect(
      locationStorageValue({
        view: "hosts",
        hostsSection: "files",
        settingsSection: "settings",
      }),
    ).toBe("hosts");
    expect(
      locationStorageValue({
        view: "settings",
        hostsSection: "list",
        settingsSection: "operations",
      }),
    ).toBe("operations");
    expect(
      locationStorageValue({
        view: "settings",
        hostsSection: "list",
        settingsSection: "credentials",
      }),
    ).toBe("credentials");
    expect(
      locationStorageValue({
        view: "network",
        hostsSection: "list",
        settingsSection: "settings",
      }),
    ).toBe("network");
  });
});
