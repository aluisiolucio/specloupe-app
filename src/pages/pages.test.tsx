import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { TopBar } from "../components/TopBar";
import type { PrivilegedState } from "../hooks/usePrivileged";
import { demoLiveTick, demoPrivilegedInfo, demoSystemInfo } from "../lib/demo";
import type { PrivilegedInfo, StorageDisk, SystemInfo } from "../lib/types";
import { BoardPage } from "./BoardPage";
import { CpuPage } from "./CpuPage";
import { GpuPage } from "./GpuPage";
import { MemoryPage } from "./MemoryPage";
import { OverviewPage } from "./OverviewPage";
import { SensorsPage } from "./SensorsPage";
import { StoragePage } from "./StoragePage";

/** Visible text, with element boundaries collapsed to " | ". */
function visibleText(element: ReactElement): string {
  return renderToStaticMarkup(element)
    .replace(/<[^>]+>/g, "|")
    .replace(/\|[|\s]*/g, " | ");
}

function privileged(data: PrivilegedInfo | null): PrivilegedState {
  return { data, loading: false, error: null, load: async () => {} };
}

describe("Overview primary storage", () => {
  const card = (info: SystemInfo) => {
    const content = visibleText(
      <OverviewPage info={info} latest={null} history={[]} paused={false} />,
    );
    return content.slice(content.indexOf("Primary storage"), content.indexOf("Connectivity"));
  };

  it("finds root on a partition that is also mounted elsewhere", () => {
    const info = demoSystemInfo();
    const root = info.storage[0].partitions[2];
    root.mountpoint = "/";
    root.mountpoints = ["/home", "/"];
    expect(card(info)).toContain("213 GiB | of 474 GiB");
    expect(card(info)).toContain("Filesystem | btrfs | Mount point | / |");
  });

  it("describes the disk that holds root, not the first disk", () => {
    const info = demoSystemInfo();
    const dataDisk: StorageDisk = {
      ...structuredClone(info.storage[0]),
      name: "sda",
      path: "/dev/sda",
      model: "Data disk",
      temperatureC: 61,
      partitions: [],
    };
    info.storage.unshift(dataDisk);
    expect(card(info)).toContain("WD PC SN740");
    expect(card(info)).toContain("43.9 °C");
    expect(card(info)).not.toContain("Data disk");
  });

  it("does not present another partition as the primary filesystem", () => {
    const info = demoSystemInfo();
    info.storage[0].partitions = info.storage[0].partitions.slice(0, 2);
    expect(card(info)).not.toContain("/boot");
    expect(card(info)).toContain("— | of 477 GiB");
  });
});

it("Storage lists every mount point", () => {
  const info = demoSystemInfo();
  const content = visibleText(<StoragePage info={info} privileged={privileged(null)} />);
  expect(content).toContain("| /, /home |");
});

it("CPU page shows both core types and the combined cache size", () => {
  const content = visibleText(<CpuPage info={demoSystemInfo()} latest={null} />);
  expect(content).toContain("| L2 | Unified | 1.3 MiB | 6 | 7.5 MiB |");
  expect(content).toContain("| L2 | Unified | 2.0 MiB | 1 | 2.0 MiB |");
});

describe("Motherboard serial", () => {
  const page = (data: PrivilegedInfo | null, serialLocked = true) => {
    const info = demoSystemInfo();
    info.board.boardSerial = null;
    info.board.serialLocked = serialLocked;
    return visibleText(<BoardPage info={info} privileged={privileged(data)} />);
  };

  it("is locked before authorization", () => {
    expect(page(null)).toContain("Board serial | Locked |");
    expect(page(null)).toContain("Serials restricted");
  });

  it("shows the value read by the helper", () => {
    const content = page(demoPrivilegedInfo());
    expect(content).toContain("Board serial | B8N0CV12D4567 |");
    expect(content).not.toContain("Locked");
    expect(content).not.toContain("Serials restricted");
  });

  it("shows a dash when the firmware has no serial", () => {
    const data = demoPrivilegedInfo();
    data.dmi!.board.fields = data.dmi!.board.fields.filter(
      (field) => field.key !== "Serial Number",
    );
    expect(page(data)).toContain("Board serial | — |");
    expect(page(null, false)).toContain("Board serial | — |");
  });

  it("stays locked when dmidecode returned nothing", () => {
    const data = demoPrivilegedInfo();
    data.dmi!.board.fields = [];
    expect(page(data)).toContain("Board serial | Locked |");
  });
});

describe("Memory capacity", () => {
  const page = (data: PrivilegedInfo | null) => {
    const live = demoLiveTick(Date.now(), 0);
    live.memory.totalBytes = 15.1 * 1024 ** 3;
    live.memory.freeBytes = 1.25 * 1024 ** 3;
    live.memory.cachedBytes = 4.75 * 1024 ** 3;
    return visibleText(
      <MemoryPage info={demoSystemInfo()} latest={live} privileged={privileged(data)} />,
    );
  };

  it("separates installed modules from what the kernel can use", () => {
    expect(page(demoPrivilegedInfo())).toContain("16.0 GiB installed · 15.1 GiB usable");
  });

  it("does not guess capacity or type before authorization", () => {
    const content = page(null);
    expect(content).not.toMatch(/GiB installed|\| DDR/);
    expect(content).toContain("15.1 GiB usable");
  });

  it("shows live free and cached memory", () => {
    expect(page(null)).toContain("Cached 4.8 GiB");
    expect(page(null)).toContain("Free 1.3 GiB");
  });
});

it("names the sensor behind the package temperature", () => {
  const live = demoLiveTick(Date.now(), 0);
  live.cpu.packageTempSource = "k10temp · Tctl";
  const info = demoSystemInfo();
  const pages = [
    <SensorsPage info={info} latest={live} history={[live]} paused={false} />,
    <OverviewPage info={info} latest={live} history={[live]} paused={false} />,
  ];
  for (const content of pages.map(visibleText)) {
    expect(content).toContain("k10temp · Tctl");
    expect(content).not.toMatch(/package id 0 \|/);
  }
});

it("keeps uptime running on the Overview", () => {
  const live = demoLiveTick(Date.now(), 0);
  live.uptimeSeconds = 9 * 86400;
  const content = visibleText(
    <OverviewPage info={demoSystemInfo()} latest={live} history={[live]} paused={false} />,
  );
  expect(content.match(/Uptime \| 9d 00h 00m/g)).toHaveLength(2);
});

it("does not present the preferred display mode as the active one", () => {
  const content = visibleText(<GpuPage info={demoSystemInfo()} latest={null} />);
  expect(content).toContain("Preferred mode | 1920x1200");
  expect(content).not.toContain("Current mode");
});

it("offers a refresh that locks while reading", () => {
  const bar = (refreshing: boolean) =>
    renderToStaticMarkup(
      <TopBar
        active="storage"
        overview={demoSystemInfo().overview}
        demo={false}
        paused={false}
        refreshing={refreshing}
        onRefresh={() => {}}
        onExport={() => {}}
      />,
    );
  expect(bar(false)).toContain("Refresh</button>");
  expect(bar(false)).not.toContain("disabled");
  expect(bar(true)).toMatch(/disabled=""[^>]*>.*Reading<\/button>/s);
});
