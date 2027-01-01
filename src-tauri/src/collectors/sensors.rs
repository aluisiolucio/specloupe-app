use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::collectors::{gpu, memory};
use crate::models::{
    BatteryLive, CoreLive, CpuLive, FanReading, GpuLive, LiveSnapshot, MemoryLive, TempReading,
};
use crate::util::{
    command_exists, now_millis, read_i64, read_trim, read_u64, run_command, sorted_dir_names,
    uptime_seconds,
};

/// Physical core address as the kernel reports it: (package id, core id).
type CoreKey = (u32, u32);

#[derive(Default)]
pub struct LiveSampler {
    previous_cpu: Option<Vec<CpuTimes>>,
    core_keys: HashMap<u32, Option<CoreKey>>,
    previous_rapl: Option<(u64, Instant, u64)>,
}

#[derive(Clone, Copy, Default)]
struct CpuTimes {
    id: u32,
    total: u64,
    idle: u64,
}

pub fn new_sampler() -> LiveSampler {
    LiveSampler::default()
}

impl LiveSampler {
    pub fn sample(&mut self) -> LiveSnapshot {
        let cpu_times = read_cpu_times();
        let frequencies = read_core_frequencies();
        let (temperatures, core_temperatures) = read_temperatures(Path::new("/sys/class/hwmon"));
        let package_temp = package_temperature(&temperatures);

        let mut per_core = Vec::new();
        for current in &cpu_times {
            let usage = self
                .previous_cpu
                .as_ref()
                .and_then(|previous| previous.iter().find(|item| item.id == current.id))
                .map(|previous| {
                    let total = current.total.saturating_sub(previous.total);
                    let idle = current.idle.saturating_sub(previous.idle);
                    if total == 0 {
                        0.0
                    } else {
                        ((total.saturating_sub(idle)) as f64 / total as f64 * 100.0)
                            .clamp(0.0, 100.0)
                    }
                })
                .unwrap_or(0.0);
            let core_key = *self
                .core_keys
                .entry(current.id)
                .or_insert_with(|| read_core_key(Path::new("/sys/devices/system/cpu"), current.id));
            per_core.push(CoreLive {
                id: current.id,
                usage_percent: usage,
                freq_mhz: frequencies.get(&current.id).copied(),
                temp_c: core_key.and_then(|key| core_temperatures.get(&key).copied()),
            });
        }
        self.previous_cpu = Some(cpu_times);

        let (package_power_w, power_locked) = self.read_rapl_power();
        let memory = read_memory();
        let battery = read_battery(Path::new("/sys/class/power_supply"));
        let fans = read_fans(Path::new("/sys/class/hwmon"));
        let gpus = read_gpus();
        let load_average = read_load_average();
        let governor = read_trim("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor");

        LiveSnapshot {
            timestamp_ms: now_millis(),
            uptime_seconds: uptime_seconds(),
            cpu: CpuLive {
                per_core,
                package_temp_c: package_temp.map(|reading| reading.value_c),
                package_temp_source: package_temp
                    .map(|reading| format!("{} · {}", reading.source, reading.label)),
                package_power_w,
                power_locked,
                load_average,
                governor,
            },
            memory,
            gpus,
            temperatures,
            fans,
            battery,
            process_count: count_processes(),
        }
    }

    fn read_rapl_power(&mut self) -> (Option<f64>, bool) {
        let energy_path = "/sys/class/powercap/intel-rapl:0/energy_uj";
        let Ok(text) = fs::read_to_string(energy_path) else {
            return (None, Path::new(energy_path).exists());
        };
        let Ok(energy) = text.trim().parse::<u64>() else {
            return (None, false);
        };
        let now = Instant::now();
        let max_range = read_u64("/sys/class/powercap/intel-rapl:0/max_energy_range_uj")
            .unwrap_or(u64::MAX);
        let watts = if let Some((previous, previous_time, previous_max)) = self.previous_rapl {
            let elapsed = now.duration_since(previous_time).as_secs_f64();
            if elapsed < 0.2 {
                None
            } else {
                let delta = if energy >= previous {
                    energy - previous
                } else {
                    previous_max.saturating_sub(previous) + energy
                };
                Some(delta as f64 / 1_000_000.0 / elapsed)
            }
        } else {
            None
        };
        self.previous_rapl = Some((energy, now, max_range));
        (watts, false)
    }
}

fn read_cpu_times() -> Vec<CpuTimes> {
    fs::read_to_string("/proc/stat")
        .map(|text| parse_cpu_times(&text))
        .unwrap_or_default()
}

fn parse_cpu_times(text: &str) -> Vec<CpuTimes> {
    let mut values = Vec::new();
    for line in text.lines() {
        // The aggregate "cpu  <user> ..." line has no id. Splitting it on whitespace
        // would turn its first counter into a phantom processor.
        let Some(rest) = line
            .strip_prefix("cpu")
            .filter(|rest| rest.starts_with(|ch: char| ch.is_ascii_digit()))
        else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let Some(id_text) = parts.next() else {
            continue;
        };
        let Ok(id) = id_text.parse::<u32>() else {
            continue;
        };
        let numbers = parts
            .filter_map(|value| value.parse::<u64>().ok())
            .collect::<Vec<_>>();
        if numbers.len() < 4 {
            continue;
        }
        let idle = numbers.get(3).copied().unwrap_or(0) + numbers.get(4).copied().unwrap_or(0);
        // Fields 9 and 10 (guest, guest_nice) are already included in user and nice.
        let total = numbers.iter().take(8).sum();
        values.push(CpuTimes { id, total, idle });
    }
    values
}

fn read_core_frequencies() -> HashMap<u32, f64> {
    let mut values = HashMap::new();
    for name in sorted_dir_names("/sys/devices/system/cpu") {
        let Some(id_text) = name.strip_prefix("cpu") else {
            continue;
        };
        let Ok(id) = id_text.parse::<u32>() else {
            continue;
        };
        if let Some(khz) = read_u64(format!(
            "/sys/devices/system/cpu/{name}/cpufreq/scaling_cur_freq"
        )) {
            values.insert(id, khz as f64 / 1000.0);
        }
    }
    values
}

/// The sensor that stands for the whole CPU. k10temp's Tctl can carry a fan-control
/// offset, so Tdie wins when a part exposes both.
fn package_temperature(temperatures: &[TempReading]) -> Option<&TempReading> {
    let cpu = || {
        temperatures
            .iter()
            .filter(|reading| reading.source == "coretemp" || reading.source == "k10temp")
    };
    ["Package id 0", "Tdie", "Tctl"]
        .iter()
        .find_map(|label| cpu().find(|reading| reading.label.eq_ignore_ascii_case(label)))
        .or_else(|| cpu().max_by(|left, right| left.value_c.total_cmp(&right.value_c)))
}

fn read_core_key(cpu_root: &Path, id: u32) -> Option<CoreKey> {
    let topology = cpu_root.join(format!("cpu{id}/topology"));
    let package = read_u64(topology.join("physical_package_id"))?;
    let core = read_u64(topology.join("core_id"))?;
    Some((package as u32, core as u32))
}

/// Reads every hwmon temperature, plus the coretemp values keyed by physical core.
fn read_temperatures(hwmon_root: &Path) -> (Vec<TempReading>, HashMap<CoreKey, f64>) {
    let mut readings = Vec::new();
    let mut core_temperatures = HashMap::new();
    for hwmon in sorted_dir_names(hwmon_root) {
        let base = hwmon_root.join(&hwmon).to_string_lossy().into_owned();
        let first_reading = readings.len();
        let source = read_trim(format!("{base}/name")).unwrap_or_else(|| hwmon.clone());
        for entry in sorted_dir_names(&base) {
            let Some(index) = entry
                .strip_prefix("temp")
                .and_then(|value| value.strip_suffix("_input"))
            else {
                continue;
            };
            let Some(raw) = read_i64(format!("{base}/{entry}")) else {
                continue;
            };
            if !(1_000..150_000).contains(&raw) {
                continue;
            }
            let label = read_trim(format!("{base}/temp{index}_label"))
                .unwrap_or_else(|| format!("Temp {index}"));
            readings.push(TempReading {
                source: source.clone(),
                label,
                value_c: raw as f64 / 1000.0,
            });
        }
        if source == "coretemp" {
            core_temperatures.extend(core_temperatures_from(&readings[first_reading..]));
        }
    }
    readings.sort_by(|left, right| {
        left.source
            .cmp(&right.source)
            .then_with(|| left.label.cmp(&right.label))
    });
    (readings, core_temperatures)
}

/// Maps one coretemp instance (one CPU package) to its "Core N" readings, where N is
/// the kernel core id.
fn core_temperatures_from(readings: &[TempReading]) -> Vec<(CoreKey, f64)> {
    let package = readings
        .iter()
        .find_map(|reading| reading.label.strip_prefix("Package id ")?.parse::<u32>().ok())
        .unwrap_or(0);
    readings
        .iter()
        .filter_map(|reading| {
            let core = reading.label.strip_prefix("Core ")?.parse::<u32>().ok()?;
            Some(((package, core), reading.value_c))
        })
        .collect()
}

/// A stopped fan reads 0 RPM, which is a measurement and not a missing sensor.
fn read_fans(hwmon_root: &Path) -> Vec<FanReading> {
    let mut readings = Vec::new();
    for hwmon in sorted_dir_names(hwmon_root) {
        let base = hwmon_root.join(&hwmon).to_string_lossy().into_owned();
        let source = read_trim(format!("{base}/name")).unwrap_or_else(|| hwmon.clone());
        for entry in sorted_dir_names(&base) {
            let Some(index) = entry
                .strip_prefix("fan")
                .and_then(|value| value.strip_suffix("_input"))
            else {
                continue;
            };
            let Some(rpm) = read_u64(format!("{base}/{entry}")) else {
                continue;
            };
            let label = read_trim(format!("{base}/fan{index}_label"))
                .unwrap_or_else(|| format!("Fan {index}"));
            readings.push(FanReading {
                source: source.clone(),
                label,
                rpm,
            });
        }
    }
    readings
}

fn read_memory() -> MemoryLive {
    let memory = memory::collect();
    MemoryLive {
        total_bytes: memory.total_bytes,
        used_bytes: memory.used_bytes,
        available_bytes: memory.available_bytes,
        free_bytes: memory.free_bytes,
        cached_bytes: memory.cached_bytes,
        swap_total_bytes: memory.swap_total_bytes,
        swap_used_bytes: memory.swap_total_bytes.saturating_sub(memory.swap_free_bytes),
    }
}

fn read_load_average() -> Vec<f64> {
    read_trim("/proc/loadavg")
        .map(|value| {
            value
                .split_whitespace()
                .take(3)
                .filter_map(|part| part.parse::<f64>().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn count_processes() -> Option<u64> {
    fs::read_dir("/proc").ok().map(|entries| {
        entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .chars()
                    .all(|ch| ch.is_ascii_digit())
            })
            .count() as u64
    })
}

fn read_battery(power_supply_root: &Path) -> Option<BatteryLive> {
    for name in sorted_dir_names(power_supply_root) {
        if !name.starts_with("BAT") {
            continue;
        }
        let base = power_supply_root.join(&name);
        // sysfs reports micro-units: µV, µA, µW, µAh and µWh.
        let micro = |file: &str| read_f64_opt(base.join(file)).map(|value| value / 1_000_000.0);
        let capacity = read_f64_opt(base.join("capacity"));
        if capacity.is_none() {
            continue;
        }
        let voltage_v = micro("voltage_now");
        // Batteries expose either power/energy or current/charge, depending on firmware.
        // Some drivers report a negative current while discharging.
        let power_w = micro("power_now")
            .or_else(|| Some(micro("current_now")?.abs() * voltage_v?));
        // Charge converts to energy at the design voltage, as UPower does; the present
        // voltage moves with load and would skew the value.
        let energy_now_wh = micro("energy_now")
            .or_else(|| Some(micro("charge_now")? * micro("voltage_min_design").or(voltage_v)?));
        return Some(BatteryLive {
            name,
            capacity_percent: capacity,
            status: read_trim(base.join("status")),
            voltage_v,
            power_w,
            energy_now_wh,
        });
    }
    None
}

fn read_f64_opt(path: impl AsRef<Path>) -> Option<f64> {
    read_trim(path)?.parse::<f64>().ok()
}

fn read_gpus() -> Vec<GpuLive> {
    let mut values = Vec::new();
    for (pci_address, card) in gpu::drm_card_paths() {
        let base = format!("/sys/class/drm/{card}");
        let freq_mhz = read_u64(format!("{base}/gt_cur_freq_mhz")).map(|value| value as f64);
        let freq_mhz = freq_mhz.or_else(|| read_amdgpu_frequency(&base));
        let usage = read_u64(format!("{base}/device/gpu_busy_percent")).map(|value| value as f64);
        let temp = read_gpu_temperature(&base);
        values.push(GpuLive {
            pci_address,
            freq_mhz,
            temp_c: temp,
            usage_percent: usage,
        });
    }

    if command_exists("nvidia-smi") {
        if let Some(output) = run_command(
            "nvidia-smi",
            &[
                "--query-gpu=pci.bus_id,clocks.current.graphics,temperature.gpu,utilization.gpu",
                "--format=csv,noheader,nounits",
            ],
        ) {
            merge_nvidia_readings(&mut values, &output);
        }
    }
    values
}

/// NVIDIA cards also have a DRM node, which carries none of these counters, so the
/// nvidia-smi values belong to that entry rather than to a second one.
fn merge_nvidia_readings(values: &mut Vec<GpuLive>, output: &str) {
    for line in output.lines() {
        let parts = line.split(',').map(str::trim).collect::<Vec<_>>();
        if parts.len() < 4 {
            continue;
        }
        let Some(pci_address) = gpu::normalize_pci_address(parts[0]) else {
            continue;
        };
        let reading = GpuLive {
            pci_address,
            freq_mhz: parts[1].parse::<f64>().ok(),
            temp_c: parts[2].parse::<f64>().ok(),
            usage_percent: parts[3].parse::<f64>().ok(),
        };
        match values
            .iter_mut()
            .find(|value| value.pci_address == reading.pci_address)
        {
            Some(value) => *value = reading,
            None => values.push(reading),
        }
    }
}

fn read_gpu_temperature(card_base: &str) -> Option<f64> {
    let mut best: Option<(u8, f64)> = None;

    // Temperature sensors registered directly below this DRM card.
    let hwmon_dir = format!("{card_base}/device/hwmon");
    for hwmon in sorted_dir_names(&hwmon_dir) {
        if let Some((priority, value)) = hwmon_gpu_temp(&format!("{hwmon_dir}/{hwmon}")) {
            if best
                .map(|(current, _)| priority < current)
                .unwrap_or(true)
            {
                best = Some((priority, value));
            }
        }
    }
    if best.is_some() {
        return best.map(|(_, value)| value);
    }

    // Fallback: a GPU hwmon instance whose parent is this card's PCI device.
    let card_device = fs::canonicalize(format!("{card_base}/device")).ok()?;
    for hwmon in sorted_dir_names("/sys/class/hwmon") {
        let base = format!("/sys/class/hwmon/{hwmon}");
        let source = read_trim(format!("{base}/name")).unwrap_or_default();
        if !matches!(source.as_str(), "amdgpu" | "nouveau" | "i915" | "xe") {
            continue;
        }
        let Ok(device) = fs::canonicalize(format!("{base}/device")) else {
            continue;
        };
        if device != card_device {
            continue;
        }
        if let Some((priority, value)) = hwmon_gpu_temp(&base) {
            if best
                .map(|(current, _)| priority < current)
                .unwrap_or(true)
            {
                best = Some((priority, value));
            }
        }
    }

    best.map(|(_, value)| value)
}

fn hwmon_gpu_temp(base: &str) -> Option<(u8, f64)> {
    let mut best: Option<(u8, f64)> = None;
    for entry in sorted_dir_names(base) {
        let Some(index) = entry
            .strip_prefix("temp")
            .and_then(|value| value.strip_suffix("_input"))
        else {
            continue;
        };
        let Some(raw) = read_i64(format!("{base}/{entry}")) else {
            continue;
        };
        if !(1_000..150_000).contains(&raw) {
            continue;
        }
        let label = read_trim(format!("{base}/temp{index}_label")).unwrap_or_default();
        let priority = match label.to_ascii_lowercase().as_str() {
            "edge" | "composite" | "junction" | "gpu" => 0,
            _ => 1,
        };
        let value = raw as f64 / 1000.0;
        if best
            .map(|(current, _)| priority < current)
            .unwrap_or(true)
        {
            best = Some((priority, value));
        }
    }
    best
}

fn read_amdgpu_frequency(base: &str) -> Option<f64> {
    let text = fs::read_to_string(format!("{base}/device/pp_dpm_sclk")).ok()?;
    let line = text.lines().find(|line| line.contains('*'))?;
    let value = line.split_whitespace().find(|part| part.ends_with("Mhz"))?;
    value.trim_end_matches("Mhz").parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::test_support::Fixture;

    const PROC_STAT: &str = "\
cpu  111659 1839 41698 5464982 1089583 19950 9086 0 0 0
cpu0 5259 48 1927 342738 66801 838 2165 0 0 0
cpu1 6100 51 2003 341002 66120 790 1980 0 0 0
intr 123456 0 9
ctxt 987654
cpufreq 1 2 3 4 5
";

    #[test]
    fn aggregate_cpu_line_is_not_a_processor() {
        let times = parse_cpu_times(PROC_STAT);
        assert_eq!(times.iter().map(|item| item.id).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(times[0].idle, 342_738 + 66_801);
        assert_eq!(times[0].total, 5259 + 48 + 1927 + 342_738 + 66_801 + 838 + 2165);
    }

    #[test]
    fn guest_time_is_not_counted_twice() {
        // 300 of the 400 user ticks ran a virtual machine.
        let times = parse_cpu_times("cpu0 400 0 100 500 0 0 0 0 300 0\n");
        assert_eq!(times[0].total, 1000);
        assert_eq!(times[0].idle, 500);
    }

    fn reading(source: &str, label: &str, value_c: f64) -> TempReading {
        TempReading {
            source: source.to_string(),
            label: label.to_string(),
            value_c,
        }
    }

    #[test]
    fn picks_the_sensor_that_represents_the_package() {
        let label = |readings: &[TempReading]| {
            package_temperature(readings).map(|reading| reading.label.clone())
        };
        let intel = [
            reading("coretemp", "Core 0", 71.0),
            reading("coretemp", "Package id 0", 70.0),
            reading("nvme", "Composite", 90.0),
        ];
        assert_eq!(label(&intel).as_deref(), Some("Package id 0"));

        let amd = [reading("k10temp", "Tccd1", 66.0), reading("k10temp", "Tctl", 62.0)];
        assert_eq!(label(&amd).as_deref(), Some("Tctl"));

        let offset_amd = [reading("k10temp", "Tctl", 90.0), reading("k10temp", "Tdie", 63.0)];
        assert_eq!(label(&offset_amd).as_deref(), Some("Tdie"));

        assert_eq!(label(&[reading("nvme", "Composite", 40.0)]), None);
    }

    #[test]
    fn nvidia_readings_fill_the_existing_drm_entry() {
        let drm = |address: &str, freq_mhz| GpuLive {
            pci_address: address.to_string(),
            freq_mhz,
            ..Default::default()
        };
        let mut values = vec![drm("0000:00:02.0", Some(300.0)), drm("0000:0a:00.0", None)];
        merge_nvidia_readings(
            &mut values,
            "00000000:0A:00.0, 1980, 61, 43\n00000000:0B:00.0, 210, 40, [N/A]\n",
        );
        assert_eq!(values.len(), 3);
        assert_eq!(values[0].freq_mhz, Some(300.0));
        assert_eq!(values[1].temp_c, Some(61.0));
        assert_eq!(values[1].usage_percent, Some(43.0));
        assert_eq!(values[2].pci_address, "0000:0b:00.0");
        assert_eq!(values[2].usage_percent, None);
    }

    #[test]
    fn maps_coretemp_labels_to_kernel_core_ids_per_package() {
        let fixture = Fixture::new("coretemp");
        for (hwmon, package, core_four) in [("hwmon2", "0", "47000"), ("hwmon10", "1", "61000")] {
            fixture.write(&format!("hwmon/{hwmon}/name"), "coretemp");
            fixture.write(&format!("hwmon/{hwmon}/temp1_input"), "54000");
            fixture.write(
                &format!("hwmon/{hwmon}/temp1_label"),
                &format!("Package id {package}"),
            );
            fixture.write(&format!("hwmon/{hwmon}/temp6_input"), core_four);
            fixture.write(&format!("hwmon/{hwmon}/temp6_label"), "Core 4");
        }
        fixture.write("hwmon/hwmon3/name", "nvme");
        fixture.write("hwmon/hwmon3/temp1_input", "31850");
        fixture.write("hwmon/hwmon3/temp1_label", "Core 4");
        fixture.write("cpu/cpu2/topology/physical_package_id", "0");
        fixture.write("cpu/cpu2/topology/core_id", "4");

        let (readings, cores) = read_temperatures(&fixture.path("hwmon"));
        assert_eq!(readings.len(), 5);
        assert_eq!(cores.len(), 2);
        assert_eq!(cores.get(&(0, 4)), Some(&47.0));
        assert_eq!(cores.get(&(1, 4)), Some(&61.0));

        let key = read_core_key(&fixture.path("cpu"), 2).expect("topology");
        assert_eq!(cores.get(&key), Some(&47.0));
        assert_eq!(read_core_key(&fixture.path("cpu"), 3), None);
    }

    #[test]
    fn keeps_stopped_fans() {
        let fixture = Fixture::new("fans");
        fixture.write("hwmon1/name", "thinkpad");
        fixture.write("hwmon1/fan1_input", "0");
        fixture.write("hwmon1/fan2_input", "2400");
        let fans = read_fans(&fixture.path(""));
        assert_eq!(fans.iter().map(|fan| fan.rpm).collect::<Vec<_>>(), [0, 2400]);
    }

    fn close(actual: Option<f64>, expected: f64) -> bool {
        actual.is_some_and(|value| (value - expected).abs() < 0.01)
    }

    #[test]
    fn derives_battery_power_and_energy_from_charge_counters() {
        let fixture = Fixture::new("battery-charge");
        fixture.write("BAT1/capacity", "79");
        fixture.write("BAT1/status", "Discharging");
        fixture.write("BAT1/voltage_now", "16335000");
        fixture.write("BAT1/voltage_min_design", "15860000");
        fixture.write("BAT1/current_now", "-690000");
        fixture.write("BAT1/charge_now", "3417000");

        let battery = read_battery(&fixture.path("")).expect("battery");
        assert!(close(battery.power_w, 11.27), "{:?}", battery.power_w);
        assert!(close(battery.energy_now_wh, 54.19), "{:?}", battery.energy_now_wh);
    }

    #[test]
    fn prefers_native_battery_power_and_energy() {
        let fixture = Fixture::new("battery-energy");
        fixture.write("BAT0/capacity", "50");
        fixture.write("BAT0/voltage_now", "12000000");
        fixture.write("BAT0/power_now", "9500000");
        fixture.write("BAT0/energy_now", "25000000");
        fixture.write("BAT0/current_now", "1");
        fixture.write("BAT0/charge_now", "1");

        let battery = read_battery(&fixture.path("")).expect("battery");
        assert!(close(battery.power_w, 9.5));
        assert!(close(battery.energy_now_wh, 25.0));
    }

    #[test]
    fn leaves_battery_power_empty_without_counters() {
        let fixture = Fixture::new("battery-bare");
        fixture.write("BAT0/capacity", "50");
        fixture.write("BAT0/current_now", "500000");

        let battery = read_battery(&fixture.path("")).expect("battery");
        assert_eq!(battery.power_w, None);
        assert_eq!(battery.energy_now_wh, None);
    }
}
