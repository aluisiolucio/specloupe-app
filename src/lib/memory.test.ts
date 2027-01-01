import { expect, it } from "vitest";

import { demoPrivilegedInfo } from "./demo";
import { installedMemory } from "./memory";

const GIB = 1024 ** 3;

function modules(...sizes: Array<string | null>) {
  const [sample] = demoPrivilegedInfo().dmi!.memoryDevices;
  return sizes.map((size) => ({ ...sample, size, populated: size !== "No Module Installed" }));
}

it("adds up populated modules in any dmidecode unit", () => {
  expect(installedMemory(modules("8 GB", "8192 MB"))).toBe(16 * GIB);
  expect(installedMemory(modules("16 GB", "No Module Installed"))).toBe(16 * GIB);
  // dmidecode 3.7 prints IEC unit names.
  expect(installedMemory(modules("No Module Installed", "8 GiB"))).toBe(8 * GIB);
  expect(installedMemory(modules("8192 MiB", "8 GiB"))).toBe(16 * GIB);
});

it("is unknown without a complete module inventory", () => {
  expect(installedMemory([])).toBeNull();
  expect(installedMemory(modules("No Module Installed"))).toBeNull();
  expect(installedMemory(modules("8 GB", null))).toBeNull();
});
