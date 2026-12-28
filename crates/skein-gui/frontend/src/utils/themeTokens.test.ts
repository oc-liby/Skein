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

function hexChannels(hex: string): [number, number, number] {
  const value = hex.replace("#", "");
  return [0, 2, 4].map((offset) =>
    Number.parseInt(value.slice(offset, offset + 2), 16),
  ) as [number, number, number];
}

function composite(rgba: string, backgroundHex: string): string {
  const match = rgba.match(
    /rgba\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*([\d.]+)\s*\)/,
  );
  if (!match) {
    throw new Error(`unsupported color ${rgba}`);
  }
  const foreground = match.slice(1, 4).map(Number);
  const alpha = Number(match[4]);
  const background = hexChannels(backgroundHex);
  const blended = foreground.map((channel, index) =>
    Math.round(channel * alpha + background[index] * (1 - alpha)),
  );
  return `#${blended
    .map((channel) => channel.toString(16).padStart(2, "0"))
    .join("")}`;
}

describe("theme tokens", () => {
  it("keeps the light theme sidebar and primary text readable", () => {
    const light = selectorBlock('[data-theme="light"]');
    const sidebarBg = tokenValue(light, "--sidebar-bg");
    const sidebarText = tokenValue(light, "--sidebar-text");
    const sidebarMuted = tokenValue(light, "--sidebar-muted");
    const accent = tokenValue(light, "--accent");
    const surface = tokenValue(light, "--surface");
    const text = tokenValue(light, "--text");
    const muted = tokenValue(light, "--text-muted");

    expect(relativeLuminance(sidebarBg)).toBeGreaterThan(0.85);
    expect(contrastRatio(sidebarBg, sidebarText)).toBeGreaterThan(10);
    expect(contrastRatio(sidebarBg, sidebarMuted)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(surface, accent)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(surface, text)).toBeGreaterThanOrEqual(12);
    expect(contrastRatio(surface, muted)).toBeGreaterThanOrEqual(4.5);
    expect(
      contrastRatio(
        tokenValue(light, "--danger"),
        tokenValue(light, "--danger-contrast"),
      ),
    ).toBeGreaterThanOrEqual(4.5);
  });

  it("uses a cool neutral canvas, a single indigo accent, and readable semantic hints", () => {
    const light = selectorBlock('[data-theme="light"]');
    const surface = tokenValue(light, "--surface");
    const canvas = tokenValue(light, "--bg");
    const accentRgb = hexChannels(tokenValue(light, "--accent"));

    expect(canvas).toBe("#f6f7f9");
    expect(relativeLuminance(canvas)).toBeGreaterThan(0.85);
    expect(relativeLuminance(canvas)).toBeLessThan(0.96);
    expect(accentRgb[2]).toBeGreaterThan(accentRgb[0]);
    expect(accentRgb[2]).toBeGreaterThan(accentRgb[1]);

    const pills = [
      ["--accent", "--accent-soft"],
      ["--success", "--success-soft"],
      ["--amber", "--amber-soft"],
      ["--danger", "--danger-soft"],
      ["--blue", "--blue-soft"],
      ["--violet", "--violet-soft"],
    ] as const;
    for (const [foreground, background] of pills) {
      const pillBackground = composite(tokenValue(light, background), surface);
      expect(
        contrastRatio(tokenValue(light, foreground), pillBackground),
        `${foreground} on ${background}`,
      ).toBeGreaterThanOrEqual(4.5);
    }
  });

  it("defines flat v2 surfaces and system typography tokens in both themes", () => {
    const dark = selectorBlock(":root");
    const light = selectorBlock('[data-theme="light"]');
    const transparentTokens = [
      "--sidebar-glow",
      "--glow-one",
      "--glow-two",
    ];
    const flatShadowTokens = [
      "--brand-mark-shadow",
      "--status-online-shadow",
      "--status-offline-shadow",
      "--shadow-sm",
      "--tab-shadow",
      "--segment-shadow",
    ];
    for (const name of transparentTokens) {
      expect(tokenValue(dark, name), `dark ${name}`).toBe("transparent");
      expect(tokenValue(light, name), `light ${name}`).toBe("transparent");
    }
    for (const name of flatShadowTokens) {
      expect(tokenValue(dark, name), `dark ${name}`).toBe("none");
      expect(tokenValue(light, name), `light ${name}`).toBe("none");
    }
    expect(css).not.toMatch(/gradient\(/);
    expect(css).toContain('"Segoe UI Variable Text"');
    expect(css).toContain('"Microsoft YaHei UI"');
    expect(css).toContain('"Cascadia Mono"');
    expect(tokenValue(dark, "--radius-lg")).toBe("10px");
    expect(tokenValue(dark, "--sidebar-width")).toBe("212px");
    expect(tokenValue(dark, "--bg")).toBe("#0f1115");
    expect(tokenValue(dark, "--accent")).toBe("#8590ff");
    expect(tokenValue(light, "--bg")).toBe("#f6f7f9");
    expect(tokenValue(light, "--accent")).toBe("#4f46e5");
  });

  it("keeps dark surfaces, sidebar text and accent readable", () => {
    const dark = selectorBlock(":root");
    const surface = tokenValue(dark, "--surface");
    const sidebar = tokenValue(dark, "--sidebar-bg");
    const text = tokenValue(dark, "--text");
    const muted = tokenValue(dark, "--text-muted");
    const accent = tokenValue(dark, "--accent");
    const accentContrast = tokenValue(dark, "--accent-contrast");

    expect(relativeLuminance(surface)).toBeLessThan(0.05);
    expect(contrastRatio(surface, text)).toBeGreaterThanOrEqual(12);
    expect(contrastRatio(surface, muted)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(surface, accent)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(accent, accentContrast)).toBeGreaterThanOrEqual(4.5);
    expect(
      contrastRatio(
        tokenValue(dark, "--danger"),
        tokenValue(dark, "--danger-contrast"),
      ),
    ).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(sidebar, text)).toBeGreaterThanOrEqual(10);
    expect(
      contrastRatio(sidebar, tokenValue(dark, "--sidebar-muted")),
    ).toBeGreaterThanOrEqual(4.5);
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
