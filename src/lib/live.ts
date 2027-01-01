import { average } from "./format";
import type { FanReading, GpuLive, LiveSnapshot } from "./types";

export function cpuLoad(snapshot: LiveSnapshot | null): number | null {
  if (!snapshot || snapshot.cpu.perCore.length === 0) {
    return null;
  }
  return average(snapshot.cpu.perCore.map((core) => core.usagePercent));
}

export function cpuFrequency(snapshot: LiveSnapshot | null): number | null {
  if (!snapshot) {
    return null;
  }
  const frequencies = snapshot.cpu.perCore
    .map((core) => core.freqMhz)
    .filter((value): value is number => value !== null && Number.isFinite(value));
  return frequencies.length > 0 ? average(frequencies) : null;
}

export function memoryPercent(snapshot: LiveSnapshot | null): number | null {
  if (!snapshot || snapshot.memory.totalBytes <= 0) {
    return null;
  }
  return (snapshot.memory.usedBytes / snapshot.memory.totalBytes) * 100;
}

/**
 * The fan shown in summary cards. ACPI fans report RPM by specification, while some vendor
 * drivers (asus-nb-wmi, for one) return values that jump by thousands between samples.
 * Next comes any spinning fan, because boards also list headers with nothing attached.
 */
export function primaryFan(snapshot: LiveSnapshot | null): FanReading | null {
  const fans = snapshot?.fans ?? [];
  return (
    fans.find((fan) => fan.source === "acpi_fan") ??
    fans.find((fan) => fan.rpm > 0) ??
    fans[0] ??
    null
  );
}

export function gpuLive(snapshot: LiveSnapshot | null, pciAddress: string): GpuLive | null {
  return snapshot?.gpus.find((gpu) => gpu.pciAddress === pciAddress) ?? null;
}

export function cpuLoadSeries(history: LiveSnapshot[]): Array<number | null> {
  return history.map((snapshot) => cpuLoad(snapshot));
}

export function cpuTempSeries(history: LiveSnapshot[]): Array<number | null> {
  return history.map((snapshot) => snapshot.cpu.packageTempC);
}

export function cpuPowerSeries(history: LiveSnapshot[]): Array<number | null> {
  return history.map((snapshot) => snapshot.cpu.packagePowerW);
}

export function memoryPercentSeries(history: LiveSnapshot[]): Array<number | null> {
  return history.map((snapshot) => memoryPercent(snapshot));
}

/** History of the current primary fan, never mixing readings from different fans. */
export function fanSeries(history: LiveSnapshot[]): Array<number | null> {
  const primary = primaryFan(history[history.length - 1] ?? null);
  return history.map(
    (snapshot) =>
      snapshot.fans.find(
        (fan) => fan.source === primary?.source && fan.label === primary.label,
      )?.rpm ?? null,
  );
}

export function gpuFreqSeries(
  history: LiveSnapshot[],
  pciAddress: string,
): Array<number | null> {
  return history.map((snapshot) => gpuLive(snapshot, pciAddress)?.freqMhz ?? null);
}

export function gpuTempSeries(
  history: LiveSnapshot[],
  pciAddress: string,
): Array<number | null> {
  return history.map((snapshot) => gpuLive(snapshot, pciAddress)?.tempC ?? null);
}

export function batterySeries(history: LiveSnapshot[]): Array<number | null> {
  return history.map((snapshot) => snapshot.battery?.capacityPercent ?? null);
}
