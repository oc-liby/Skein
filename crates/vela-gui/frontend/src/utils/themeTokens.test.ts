import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const tokensPath = resolve(
  dirname(fileURLToPath(import.meta.url)),
  "../styles/tokens.css",
);
const css = readFileSync(tokensPath, "utf8");

function selectorBlock(selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = css.match(new RegExp(`${escaped}\\s*\\{([\\s\\S]*?)\\}`));
  if (!match) {
    throw new Error(`missing selector ${selector}`);
  }
  return match[1];
}

function tokenValue(block: string, name: string): string {
  const match = block.match(new RegExp(`${name}:\\s*([^;]+);`));
  if (!match) {
    throw new Error(`missing token ${name}`);
  }
  return match[1].trim();
}

function relativeLuminance(hex: string): number {
  const value = hex.replace("#", "");
  const channels = [0, 2, 4].map((offset) => {
    const channel = Number.parseInt(value.slice(offset, offset + 2), 16) / 255;
    return channel <= 0.03928
      ? channel / 12.92
      : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return (
    0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]
  );
}

function contrastRatio(first: string, second: string): number {
  const lighter = Math.max(relativeLuminance(first), relativeLuminance(second));
  const darker = Math.min(relativeLuminance(first), relativeLuminance(second));
  return (lighter + 0.05) / (darker + 0.05);
}

describe("theme tokens", () => {
  it("keeps the light theme sidebar and primary text readable", () => {
    const light = selectorBlock('[data-theme="light"]');
    const sidebarBg = tokenValue(light, "--sidebar-bg");
    const sidebarText = tokenValue(light, "--sidebar-text");
    const accent = tokenValue(light, "--accent");
    const surface = tokenValue(light, "--surface");
    const muted = tokenValue(light, "--text-muted");

    expect(relativeLuminance(sidebarBg)).toBeGreaterThan(0.85);
    expect(contrastRatio(sidebarBg, sidebarText)).toBeGreaterThan(10);
    expect(contrastRatio(surface, accent)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(surface, muted)).toBeGreaterThanOrEqual(4.5);
  });

  it("defines theme-dependent sidebar and status tokens in both themes", () => {
    const dark = selectorBlock(":root");
    const light = selectorBlock('[data-theme="light"]');
    const required = [
      "--sidebar-bg",
      "--sidebar-end",
      "--sidebar-border",
      "--sidebar-text",
      "--sidebar-muted",
      "--sidebar-hover",
      "--sidebar-glow",
      "--sidebar-active-start",
      "--sidebar-active-end",
      "--sidebar-active-border",
      "--sidebar-active-text",
      "--sidebar-icon-bg",
      "--sidebar-icon-active-bg",
      "--sidebar-pill-bg",
      "--brand-mark-bg",
      "--brand-mark-text",
      "--brand-mark-shadow",
      "--status-neutral",
      "--status-online",
      "--status-online-shadow",
      "--status-offline",
      "--status-offline-shadow",
      "--status-pending",
      "--accent-border",
      "--accent-border-soft",
      "--accent-glow",
      "--badge-success-border",
      "--badge-warning-border",
      "--badge-danger-border",
      "--badge-info-border",
      "--badge-teal-border",
      "--badge-violet-border",
      "--banner-danger-border",
      "--inline-danger-border",
      "--inline-warning-border",
      "--inline-info-border",
      "--inline-success-border",
      "--progress-shimmer",
      "--tab-shadow",
      "--segment-shadow",
    ];
    for (const name of required) {
      expect(tokenValue(dark, name), `dark ${name}`).not.toBe("");
      expect(tokenValue(light, name), `light ${name}`).not.toBe("");
    }
    expect(relativeLuminance(tokenValue(dark, "--sidebar-bg"))).toBeLessThan(
      0.05,
    );
  });
});
