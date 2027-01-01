import { describe, expect, it } from "vitest";

import { demoLiveTick } from "./demo";
import { fanSeries, gpuLive, primaryFan } from "./live";
import type { FanReading, LiveSnapshot } from "./types";

function snapshot(fans: FanReading[]): LiveSnapshot {
  return { ...demoLiveTick(0, 0), fans };
}

const acpi = (rpm: number): FanReading => ({ source: "acpi_fan", label: "Fan 1", rpm });
const asus = (rpm: number): FanReading => ({ source: "asus", label: "cpu_fan", rpm });
const header = (index: number, rpm: number): FanReading => ({
  source: "nct6775",
  label: `Fan ${index}`,
  rpm,
});

describe("primaryFan", () => {
  it("prefers the ACPI fan regardless of hwmon order, even when stopped", () => {
    expect(primaryFan(snapshot([asus(13500), acpi(2557)]))?.source).toBe("acpi_fan");
    expect(primaryFan(snapshot([asus(700), acpi(0)]))?.rpm).toBe(0);
  });

  it("skips empty motherboard headers", () => {
    expect(primaryFan(snapshot([header(1, 0), header(2, 1180)]))?.label).toBe("Fan 2");
  });

  it("reports a stopped fan instead of a missing tachometer", () => {
    expect(primaryFan(snapshot([header(1, 0)]))?.rpm).toBe(0);
    expect(primaryFan(snapshot([]))).toBeNull();
  });
});

it("fanSeries follows one fan through the history", () => {
  const history = [
    snapshot([header(1, 900), header(2, 1500)]),
    snapshot([header(2, 1400)]),
    snapshot([header(1, 0), header(2, 1300)]),
  ];
  expect(fanSeries(history)).toEqual([1500, 1400, 1300]);
  expect(fanSeries([])).toEqual([]);
});

it("gpuLive never borrows readings from another GPU", () => {
  const live = snapshot([]);
  expect(gpuLive(live, "0000:00:02.0")?.freqMhz).toBeGreaterThan(0);
  expect(gpuLive(live, "0000:01:00.0")).toBeNull();
});
