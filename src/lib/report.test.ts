import { describe, expect, it } from "vitest";

import { demoLiveTick, demoPrivilegedInfo, demoSystemInfo } from "./demo";
import { buildReport, type ReportFormat } from "./report";

const LUKS_UUID = "0c8f1d52-3a5b-4f0e-9c1d-7be2a4d6f901";
const ROOT_UUID = "3d9e6a70-52c4-4b18-8f3e-91a7c05d2be6";
const FAT_UUID = "3A21-8F07";

function encryptedSystem() {
  const info = demoSystemInfo();
  info.software.kernelCmdline =
    `BOOT_IMAGE=(hd0,gpt2)/vmlinuz root=UUID=${ROOT_UUID} ro rootflags=subvol=root ` +
    `rd.luks.uuid=luks-${LUKS_UUID} rd.luks.name=${LUKS_UUID}=cryptroot ` +
    "resume=PARTUUID=1234abcd-02 systemd.mount-extra=/dev/disk/by-uuid/5E1B-77C0:/data quiet";
  const [efi, , root] = info.storage[0].partitions;
  efi.uuid = FAT_UUID;
  efi.mountpoint = `/run/media/user/${FAT_UUID}`;
  efi.mountpoints = [`/run/media/user/${FAT_UUID}`];
  root.uuid = ROOT_UUID;
  root.name = `luks-${LUKS_UUID}`;
  return info;
}

function report(format: ReportFormat, includeSensitive: boolean) {
  return buildReport({
    info: encryptedSystem(),
    privileged: demoPrivilegedInfo(),
    live: null,
    format,
    includeSensitive,
  });
}

describe.each<ReportFormat>(["md", "json"])("%s report", (format) => {
  it("omits UUIDs from every field by default", () => {
    const content = report(format, false);
    expect(content).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i);
    for (const identifier of [FAT_UUID, "1234abcd-02", "5E1B-77C0"]) {
      expect(content).not.toContain(identifier);
    }
  });

  it("keeps the rest of the kernel command line", () => {
    const content = report(format, false);
    expect(content).toContain("root=UUID=[omitted] ro rootflags=subvol=root");
    expect(content).toContain("rd.luks.name=[omitted]=cryptroot");
    expect(content).toContain("quiet");
  });

  it("includes UUIDs after opting in", () => {
    const content = report(format, true);
    for (const identifier of [ROOT_UUID, LUKS_UUID, FAT_UUID]) {
      expect(content).toContain(identifier);
    }
  });
});

it("does not modify the data shown on screen", () => {
  const info = encryptedSystem();
  const before = structuredClone(info);
  buildReport({ info, privileged: null, live: null, format: "md", includeSensitive: false });
  expect(info).toEqual(before);
});

it("lists every mount point and cache instance in Markdown", () => {
  const info = demoSystemInfo();
  const content = buildReport({
    info,
    privileged: null,
    live: null,
    format: "md",
    includeSensitive: false,
  });
  expect(content).toContain("| /, /home |");
  expect(content).toContain("| L2 | Unified | 1.3 MiB | 6 | 7.5 MiB | 10 | 64 | 0-1 +5 |");
  expect(content).toContain("| L2 | Unified | 2.0 MiB | 1 | 2.0 MiB | 16 | 64 | 12-15 |");
});

it("omits network boot addresses from the kernel command line", () => {
  const info = demoSystemInfo();
  info.software.kernelCmdline =
    "BOOT_IMAGE=/vmlinuz-5.15.0.91-generic root=/dev/nfs nfsroot=10.1.2.3:/srv/root,vers=4.2 " +
    "ip=10.1.2.40::10.1.2.1:255.255.255.0:nova:eno1:none BOOTIF=01-aa-bb-cc-dd-ee-ff " +
    "ifname=lan:aa:bb:cc:dd:ee:0f rd.route=[2001:db8::]/32:eno1 netroot=iscsi:@[2001:db8::7]::::iqn quiet";
  const build = (includeSensitive: boolean) =>
    buildReport({ info, privileged: null, live: null, format: "json", includeSensitive });

  const redacted = JSON.parse(build(false)).system.software.kernelCmdline;
  expect(redacted).toBe(
    "BOOT_IMAGE=/vmlinuz-5.15.0.91-generic root=/dev/nfs nfsroot=[omitted]:/srv/root,vers=4.2 " +
      "ip=[omitted] BOOTIF=[omitted] ifname=[omitted] rd.route=[omitted] " +
      "netroot=iscsi:@[omitted]::::iqn quiet",
  );
  expect(build(true)).toContain("ip=10.1.2.40::10.1.2.1");
});

it("reports the current uptime and the primary fan", () => {
  const live = demoLiveTick(Date.now(), 0);
  live.uptimeSeconds = 3 * 86400 + 4 * 3600 + 5 * 60;
  live.fans = [
    { source: "asus", label: "cpu_fan", rpm: 13500 },
    { source: "acpi_fan", label: "Fan 1", rpm: 2557 },
  ];
  const content = buildReport({
    info: demoSystemInfo(),
    privileged: null,
    live,
    format: "md",
    includeSensitive: false,
  });
  expect(content).toContain("| Uptime | 3d 04h 05m |");
  expect(content).toContain("| Fan speed | 2,557 RPM |");
});
