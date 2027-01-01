import type { DimmInfo } from "./types";

const UNITS: Record<string, number> = {
  k: 1024,
  m: 1024 ** 2,
  g: 1024 ** 3,
  t: 1024 ** 4,
};

/** dmidecode prints "16 GB" or "16 GiB" depending on its version; both are binary units. */
function moduleBytes(size: string | null): number | null {
  const match = /^(\d+)\s*([kmgt])i?b$/i.exec(size?.trim() ?? "");
  return match ? Number(match[1]) * UNITS[match[2].toLowerCase()] : null;
}

/**
 * Physical memory according to SMBIOS, or null when it is unknown. The kernel total is
 * always smaller, since firmware and integrated graphics reserve part of it.
 */
export function installedMemory(modules: DimmInfo[]): number | null {
  const sizes = modules
    .filter((module) => module.populated)
    .map((module) => moduleBytes(module.size));
  if (sizes.length === 0) {
    return null;
  }
  return sizes.reduce<number | null>(
    (sum, size) => (sum === null || size === null ? null : sum + size),
    0,
  );
}
