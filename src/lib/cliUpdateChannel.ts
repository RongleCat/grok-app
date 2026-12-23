/** Release tracks and explicit Grok Build generation switches. */
export type CliSwitchableChannel = "stable" | "alpha" | "unified" | "legacy-stable";
export type CliReleaseChannel = CliSwitchableChannel | "unknown";

export function normalizeCliChannel(
  raw: string | null | undefined,
): CliReleaseChannel {
  const value = String(raw ?? "").trim().toLowerCase();
  switch (value) {
    case "stable":
    case "alpha":
    case "unified":
    case "legacy-stable":
      return value;
    default:
      return "unknown";
  }
}

export function canSwitchCliChannel(
  current: string | null | undefined,
  target: CliSwitchableChannel,
): boolean {
  const cur = normalizeCliChannel(current);
  if (target === "legacy-stable") return cur === "unified";
  if (target === "stable" && cur === "legacy-stable") return false;
  return cur !== target;
}

/** Show the exact command in confirmation, independent of translated names. */
export function cliSwitchCommand(target: CliSwitchableChannel): string {
  return target === "unified"
    ? "grok update --channel unified"
    : `grok update --${target}`;
}

/**
 * Validate a version pin for `grok update --version`.
 * Semver-ish only; rejects flags, paths, and empty input.
 */
export function isValidCliVersionPin(raw: string | null | undefined): boolean {
  const t = String(raw ?? "").trim();
  if (!t || t.length > 64) return false;
  if (t.startsWith("-") || t.includes("/") || t.includes("\\") || /\s/.test(t)) {
    return false;
  }
  let hasDigit = false;
  for (const c of t) {
    if (c >= "0" && c <= "9") {
      hasDigit = true;
      continue;
    }
    if (
      (c >= "a" && c <= "z") ||
      (c >= "A" && c <= "Z") ||
      c === "." ||
      c === "-" ||
      c === "+" ||
      c === "_"
    ) {
      continue;
    }
    return false;
  }
  return hasDigit;
}

const CHANNEL_LABELS = {
  stable: "settings.cliChannel.stable",
  alpha: "settings.cliChannel.alpha",
  unified: "settings.cliChannel.unified",
  "legacy-stable": "settings.cliChannel.legacy",
  unknown: "settings.cliChannel.unknown",
} as const satisfies Record<CliReleaseChannel, string>;

export function cliChannelLabelKey(channel: string | null | undefined) {
  return CHANNEL_LABELS[normalizeCliChannel(channel)];
}

export function formatCliUpdateStatus(input: {
  currentVersion?: string | null;
  latestVersion?: string | null;
  channel?: string | null;
  updateAvailable?: boolean;
}): {
  current: string;
  latest: string;
  channel: CliReleaseChannel;
  updateAvailable: boolean;
} {
  const current = String(input.currentVersion ?? "").trim() || "—";
  const latest = String(input.latestVersion ?? "").trim() || current;
  // A 2.x check can omit channel, even on a fully up-to-date installation.
  const channel = /^(?:grok(?: build)?\s+)?v?2\.\d/i.test(current)
    ? "unified"
    : normalizeCliChannel(input.channel);
  const updateAvailable = Boolean(input.updateAvailable);
  return { current, latest, channel, updateAvailable };
}

/** Missing wsl.exe also belongs to the WSL backend. Never offer native repair there. */
export function isWslCliSource(source?: string | null): boolean {
  return source === "wsl" || !!source?.startsWith("wsl_");
}
