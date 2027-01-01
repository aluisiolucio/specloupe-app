use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::models::{CacheInfo, CoreTopology, CpuInfo, Vulnerability};
use crate::util::{read_f64, read_trim, read_u64, sorted_dir_names};

const CPU_ROOT: &str = "/sys/devices/system/cpu";

pub fn collect() -> CpuInfo {
    let cpu_root = Path::new(CPU_ROOT);
    let cpuinfo = read_cpuinfo();
    let model = cpuinfo
        .get("model name")
        .or_else(|| cpuinfo.get("Model"))
        .or_else(|| cpuinfo.get("Hardware"))
        .cloned();
    let vendor = cpuinfo
        .get("vendor_id")
        .or_else(|| cpuinfo.get("CPU implementer"))
        .cloned();

    let topology = collect_topology(cpu_root);
    let threads = topology.iter().map(|core| core.threads.len() as u32).sum();
    let sockets = topology
        .iter()
        .map(|core| core.package_id)
        .collect::<HashSet<_>>()
        .len() as u32;

    let current_mhz = {
        let values = topology
            .iter()
            .filter_map(|core| core.current_mhz)
            .collect::<Vec<_>>();
        if values.is_empty() {
            None
        } else {
            Some(values.iter().sum::<f64>() / values.len() as f64)
        }
    };

    // Hybrid and favored-core CPUs have different limits per core, so cpu0 alone is not
    // representative.
    let base_mhz = core_frequencies_mhz(cpu_root, "base_frequency")
        .into_iter()
        .reduce(f64::max);
    let max_mhz = core_frequencies_mhz(cpu_root, "cpuinfo_max_freq")
        .into_iter()
        .reduce(f64::max);
    let min_mhz = core_frequencies_mhz(cpu_root, "cpuinfo_min_freq")
        .into_iter()
        .reduce(f64::min);

    let flags = cpuinfo
        .get("flags")
        .or_else(|| cpuinfo.get("Features"))
        .map(|value| {
            let mut values = value
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            values.sort();
            values.dedup();
            values
        })
        .unwrap_or_default();

    let mut virtualizations = Vec::new();
    if flags.iter().any(|flag| flag == "vmx") {
        virtualizations.push("Intel VT-x".to_string());
    }
    if flags.iter().any(|flag| flag == "svm") {
        virtualizations.push("AMD-V".to_string());
    }

    CpuInfo {
        model,
        vendor,
        family: cpuinfo.get("cpu family").cloned(),
        model_id: cpuinfo.get("model").cloned(),
        stepping: cpuinfo.get("stepping").cloned(),
        microcode: read_trim("/sys/devices/system/cpu/cpu0/microcode/version")
            .or_else(|| cpuinfo.get("microcode").cloned()),
        architecture: Some(std::env::consts::ARCH.to_string()),
        sockets,
        cores: topology.len() as u32,
        threads,
        base_mhz,
        max_mhz,
        min_mhz,
        current_mhz,
        governor: read_trim("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        driver: read_trim("/sys/devices/system/cpu/cpu0/cpufreq/scaling_driver"),
        energy_preference: read_trim(
            "/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference",
        ),
        virtualizations,
        flags,
        caches: collect_caches(cpu_root),
        topology,
        vulnerabilities: collect_vulnerabilities(),
    }
}

fn read_cpuinfo() -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string("/proc/cpuinfo") else {
        return values;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            values
                .entry(key.trim().to_string())
                .or_insert_with(|| value.trim().to_string());
        }
    }
    values
}

/// Logical processor ids in numeric order (the directory listing sorts cpu10 before cpu2).
fn cpu_ids(cpu_root: &Path) -> Vec<u32> {
    let mut ids = sorted_dir_names(cpu_root)
        .iter()
        .filter_map(|name| name.strip_prefix("cpu")?.parse::<u32>().ok())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

fn core_frequencies_mhz(cpu_root: &Path, file: &str) -> Vec<f64> {
    cpu_ids(cpu_root)
        .into_iter()
        .filter_map(|id| read_f64(cpu_root.join(format!("cpu{id}/cpufreq/{file}"))))
        .map(|khz| khz / 1000.0)
        .collect()
}

fn collect_topology(cpu_root: &Path) -> Vec<CoreTopology> {
    #[derive(Default)]
    struct Group {
        core_id: u32,
        package_id: u32,
        threads: Vec<u32>,
        max_khz: Option<u64>,
        current_khz_sum: u64,
        current_khz_count: u64,
    }

    let mut groups: BTreeMap<(u32, u32), Group> = BTreeMap::new();

    for id in cpu_ids(cpu_root) {
        let base = cpu_root.join(format!("cpu{id}")).to_string_lossy().into_owned();
        if read_trim(format!("{base}/online")).as_deref() == Some("0") {
            continue;
        }
        let Some(core_id) = read_u64(format!("{base}/topology/core_id")).map(|v| v as u32) else {
            continue;
        };
        let Some(package_id) =
            read_u64(format!("{base}/topology/physical_package_id")).map(|v| v as u32)
        else {
            continue;
        };
        let group = groups
            .entry((package_id, core_id))
            .or_insert_with(|| Group {
                core_id,
                package_id,
                ..Default::default()
            });
        group.threads.push(id);
        if let Some(max_khz) = read_u64(format!("{base}/cpufreq/cpuinfo_max_freq")) {
            group.max_khz = Some(group.max_khz.map_or(max_khz, |current| current.max(max_khz)));
        }
        if let Some(current_khz) = read_u64(format!("{base}/cpufreq/scaling_cur_freq")) {
            group.current_khz_sum += current_khz;
            group.current_khz_count += 1;
        }
    }

    groups
        .into_values()
        .map(|mut group| {
            group.threads.sort_unstable();
            CoreTopology {
                core_id: group.core_id,
                package_id: group.package_id,
                threads: group.threads,
                max_mhz: group.max_khz.map(|value| value as f64 / 1000.0),
                current_mhz: if group.current_khz_count > 0 {
                    Some(group.current_khz_sum as f64 / group.current_khz_count as f64 / 1000.0)
                } else {
                    None
                },
            }
        })
        .collect()
}

/// Collects every cache in the system, one row per distinct geometry. Each physical
/// cache is listed under all CPUs that share it, so instances are told apart by their
/// shared CPU list.
fn collect_caches(cpu_root: &Path) -> Vec<CacheInfo> {
    let mut caches: Vec<CacheInfo> = Vec::new();
    let mut seen = HashSet::new();
    for id in cpu_ids(cpu_root) {
        let cache_root = cpu_root.join(format!("cpu{id}/cache"));
        for name in sorted_dir_names(&cache_root) {
            if !name.starts_with("index") {
                continue;
            }
            let base = cache_root.join(&name);
            let Some(level) = read_u64(base.join("level")).map(|value| value as u32) else {
                continue;
            };
            let Some(kind) = read_trim(base.join("type")) else {
                continue;
            };
            let Some(size_bytes) = read_trim(base.join("size"))
                .and_then(|value| crate::util::parse_size_bytes(&value))
            else {
                continue;
            };
            let shared_by = read_trim(base.join("shared_cpu_list"));
            let instance = shared_by.clone().unwrap_or_else(|| id.to_string());
            if !seen.insert((level, kind.clone(), instance)) {
                continue;
            }
            let ways = read_u64(base.join("ways_of_associativity")).map(|value| value as u32);
            let line_size = read_u64(base.join("coherency_line_size")).map(|value| value as u32);
            if let Some(cache) = caches.iter_mut().find(|cache| {
                cache.level == level
                    && cache.kind == kind
                    && cache.size_bytes == size_bytes
                    && cache.ways == ways
                    && cache.line_size == line_size
            }) {
                cache.instances += 1;
                continue;
            }
            caches.push(CacheInfo {
                level,
                kind,
                size_bytes,
                instances: 1,
                ways,
                line_size,
                shared_by,
            });
        }
    }
    // Stable sort: within a level and type, rows keep CPU order (P-cores before E-cores).
    caches.sort_by(|left, right| {
        left.level
            .cmp(&right.level)
            .then_with(|| left.kind.cmp(&right.kind))
    });
    caches
}

fn collect_vulnerabilities() -> Vec<Vulnerability> {
    let mut values = Vec::new();
    for name in sorted_dir_names("/sys/devices/system/cpu/vulnerabilities") {
        let Some(status) = read_trim(format!("/sys/devices/system/cpu/vulnerabilities/{name}"))
        else {
            continue;
        };
        let lower = status.to_ascii_lowercase();
        let level = if lower.contains("not affected") {
            "safe"
        } else if lower.starts_with("vulnerable") {
            "vulnerable"
        } else if lower.contains("mitigation") {
            "mitigated"
        } else {
            "unknown"
        };
        values.push(Vulnerability {
            name,
            status,
            level: level.to_string(),
        });
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::test_support::Fixture;

    /// Two P-cores with two threads each (one of them favored) and a cluster of four
    /// E-cores sharing one L2, mirroring a 13th-gen Intel laptop part.
    fn hybrid_cpu(name: &str) -> Fixture {
        let fixture = Fixture::new(name);
        let cache = |cpu: u32, index: u32, level: &str, kind: &str, size: &str, shared: &str| {
            let base = format!("cpu{cpu}/cache/index{index}");
            fixture.write(&format!("{base}/level"), level);
            fixture.write(&format!("{base}/type"), kind);
            fixture.write(&format!("{base}/size"), size);
            fixture.write(&format!("{base}/shared_cpu_list"), shared);
        };
        for cpu in 0..8u32 {
            let p_core = cpu < 4;
            let (core, max, base_khz) = match cpu {
                0 | 1 => (0, "4700000", "2400000"),
                2 | 3 => (4, "4900000", "2400000"),
                _ => (20 + cpu, "3600000", "1800000"),
            };
            fixture.write(&format!("cpu{cpu}/topology/core_id"), &core.to_string());
            fixture.write(&format!("cpu{cpu}/topology/physical_package_id"), "0");
            fixture.write(&format!("cpu{cpu}/cpufreq/cpuinfo_max_freq"), max);
            fixture.write(&format!("cpu{cpu}/cpufreq/base_frequency"), base_khz);

            let pair = if cpu < 2 { "0-1" } else { "2-3" };
            let own = cpu.to_string();
            let (l1_shared, l1d, l2, l2_shared) = if p_core {
                (pair, "48K", "1280K", pair)
            } else {
                (own.as_str(), "32K", "2048K", "4-7")
            };
            cache(cpu, 0, "1", "Data", l1d, l1_shared);
            cache(cpu, 2, "2", "Unified", l2, l2_shared);
            cache(cpu, 3, "3", "Unified", "24576K", "0-7");
        }
        fixture.write("cpufreq/policy0/cpuinfo_max_freq", "1");
        fixture
    }

    #[test]
    fn reads_clock_limits_from_every_core() {
        let fixture = hybrid_cpu("cpu-clocks");
        let max = core_frequencies_mhz(&fixture.path(""), "cpuinfo_max_freq");
        assert_eq!(max.len(), 8);
        assert_eq!(max.into_iter().reduce(f64::max), Some(4900.0));
        let base = core_frequencies_mhz(&fixture.path(""), "base_frequency");
        assert_eq!(base.into_iter().reduce(f64::max), Some(2400.0));
    }

    #[test]
    fn counts_each_physical_cache_once_across_core_types() {
        let fixture = hybrid_cpu("cpu-caches");
        let caches = collect_caches(&fixture.path(""));
        let rows = caches
            .iter()
            .map(|cache| {
                (
                    cache.level,
                    cache.size_bytes / 1024,
                    cache.instances,
                    cache.shared_by.as_deref().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                (1, 48, 2, "0-1"),
                (1, 32, 4, "4"),
                (2, 1280, 2, "0-1"),
                (2, 2048, 1, "4-7"),
                (3, 24576, 1, "0-7"),
            ]
        );
    }

    #[test]
    fn groups_hybrid_threads_by_physical_core() {
        let fixture = hybrid_cpu("cpu-topology");
        let topology = collect_topology(&fixture.path(""));
        assert_eq!(topology.len(), 6);
        assert_eq!(topology[0].threads, [0, 1]);
        assert_eq!(topology[1].max_mhz, Some(4900.0));
        assert_eq!(topology[5].threads, [7]);
    }
}
