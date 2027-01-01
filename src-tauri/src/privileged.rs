use std::process::Command;

use serde_json::Value;

use crate::collectors::storage;
use crate::models::{
    DimmInfo, DmiInfo, DmiProcessor, DmiSection, KeyValue, PrivilegedInfo, SmartInfo,
};
use crate::util::{command_exists, is_root, parse_size_bytes};

const HELPER_SCRIPT: &str = r#"set -u
DMIDECODE="$(command -v dmidecode || true)"
SMARTCTL="$(command -v smartctl || true)"
echo "===DMI==="
if [ -n "$DMIDECODE" ]; then
  "$DMIDECODE" -t 0,1,2,3,4,7,17 2>/dev/null || true
fi
for dev in "$@"; do
  case "$dev" in
    /dev/*) ;;
    *) continue ;;
  esac
  echo "===SMART:$dev==="
  if [ -n "$SMARTCTL" ]; then
    "$SMARTCTL" -j -a "$dev" 2>/dev/null || true
  fi
done
echo "===END==="
"#;

pub fn available() -> bool {
    is_root() || command_exists("pkexec")
}

pub fn load() -> Result<PrivilegedInfo, String> {
    if !available() {
        return Err("pkexec is not available on this system.".to_string());
    }

    let disks = storage::collect()
        .into_iter()
        .map(|disk| disk.path)
        .filter(|path| valid_device_path(path))
        .collect::<Vec<_>>();

    let mut command = if is_root() {
        let mut command = Command::new("/bin/bash");
        command.args(["-c", HELPER_SCRIPT, "specloupe-helper"]);
        command
    } else {
        let mut command = Command::new("pkexec");
        command.args(["/bin/bash", "-c", HELPER_SCRIPT, "specloupe-helper"]);
        command
    };
    command.args(&disks);

    let output = command
        .output()
        .map_err(|error| format!("Could not start the privileged helper: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            return Err("Administrator access was not granted.".to_string());
        }
        return Err(format!("Administrator access was not granted: {stderr}"));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_helper_output(&text))
}

fn valid_device_path(path: &str) -> bool {
    path.starts_with("/dev/")
        && !path.contains("..")
        && path
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_' | '.'))
}

fn parse_helper_output(text: &str) -> PrivilegedInfo {
    let mut dmi_text = String::new();
    let mut smart_sections: Vec<(String, String)> = Vec::new();
    let mut current: Option<(String, String)> = None;

    for line in text.lines() {
        if line == "===DMI===" {
            if let Some((name, body)) = current.take() {
                smart_sections.push((name, body));
            }
            current = Some(("DMI".to_string(), String::new()));
        } else if let Some(value) = line.strip_prefix("===SMART:") {
            if let Some((name, body)) = current.take() {
                if name == "DMI" {
                    dmi_text = body;
                } else if let Some(device) = name.strip_prefix("SMART:") {
                    smart_sections.push((device.to_string(), body));
                }
            }
            let device = value.trim_end_matches('=').to_string();
            current = Some((format!("SMART:{device}"), String::new()));
        } else if line == "===END===" {
            break;
        } else if let Some((_, body)) = current.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some((name, body)) = current {
        if name == "DMI" {
            dmi_text = body;
        } else if let Some(device) = name.strip_prefix("SMART:") {
            smart_sections.push((device.to_string(), body));
        }
    }

    let dmi = Some(parse_dmi(&dmi_text));
    let mut warnings = Vec::new();
    let mut smart = Vec::new();
    for (device, body) in smart_sections {
        if body.trim().is_empty() {
            continue;
        }
        match parse_smart(&device, &body) {
            Some(info) => {
                if info.health_passed == Some(false) {
                    warnings.push(format!("SMART health check failed for {device}."));
                }
                smart.push(info);
            }
            None => warnings.push(format!("SMART data could not be read for {device}.")),
        }
    }

    PrivilegedInfo {
        dmi,
        smart,
        warnings,
    }
}

#[derive(Debug, Default)]
struct DmiRecord {
    handle: String,
    dmi_type: u32,
    title: String,
    fields: Vec<KeyValue>,
}

fn parse_dmi(text: &str) -> DmiInfo {
    let mut records: Vec<DmiRecord> = Vec::new();
    let mut current: Option<DmiRecord> = None;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Handle ").filter(|rest| rest.starts_with("0x")) {
            if let Some(record) = current.take() {
                records.push(record);
            }
            let dmi_type = line
                .split("DMI type ")
                .nth(1)
                .and_then(|value| value.split(',').next())
                .and_then(|value| value.trim().parse::<u32>().ok())
                .unwrap_or(0);
            current = Some(DmiRecord {
                handle: rest.split(',').next().unwrap_or_default().trim().to_string(),
                dmi_type,
                ..Default::default()
            });
            continue;
        }
        let Some(record) = current.as_mut() else {
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            record.title = line.trim().to_string();
            continue;
        }
        if let Some((key, value)) = line.trim().split_once(':') {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty() && !value.is_empty() {
                record.fields.push(KeyValue {
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    if let Some(record) = current {
        records.push(record);
    }

    let mut info = DmiInfo::default();
    for record in &records {
        match record.dmi_type {
            0 => info.bios = section_from(record),
            1 => info.system = section_from(record),
            2 => info.board = section_from(record),
            3 => info.chassis = section_from(record),
            4 => {
                if let Some(processor) = processor_from(record, &records) {
                    info.processors.push(processor);
                }
            }
            17 => info.memory_devices.push(dimm_from(record)),
            _ => {}
        }
    }
    info
}

fn section_from(record: &DmiRecord) -> DmiSection {
    DmiSection {
        title: if record.title.is_empty() {
            format!("DMI type {}", record.dmi_type)
        } else {
            record.title.clone()
        },
        fields: record
            .fields
            .iter()
            .filter(|field| !is_placeholder(&field.value))
            .cloned()
            .collect(),
    }
}

fn dimm_from(record: &DmiRecord) -> DimmInfo {
    let size = field_value(record, "Size");
    let populated = size
        .as_deref()
        .map(|value| {
            !value.contains("No Module")
                && !value.starts_with("0 ")
                && !value.eq_ignore_ascii_case("Unknown")
        })
        .unwrap_or(false);
    DimmInfo {
        locator: field_value(record, "Locator"),
        bank_locator: field_value(record, "Bank Locator"),
        size,
        kind: field_value(record, "Type"),
        speed: field_value(record, "Speed"),
        configured_speed: field_value(record, "Configured Memory Speed"),
        manufacturer: field_value(record, "Manufacturer"),
        serial: field_value(record, "Serial Number"),
        part_number: field_value(record, "Part Number"),
        rank: field_value(record, "Rank"),
        voltage: field_value(record, "Voltage"),
        form_factor: field_value(record, "Form Factor"),
        populated,
    }
}

fn processor_from(record: &DmiRecord, records: &[DmiRecord]) -> Option<DmiProcessor> {
    let socket = field_value(record, "Socket Designation");
    if socket.is_none() && record.fields.is_empty() {
        return None;
    }
    Some(DmiProcessor {
        socket,
        version: field_value(record, "Version"),
        max_speed: field_value(record, "Max Speed"),
        current_speed: field_value(record, "Current Speed"),
        core_count: field_value(record, "Core Count"),
        thread_count: field_value(record, "Thread Count"),
        l2_cache: l2_cache_size(record, records),
        l3_cache: cache_size(record, "L3 Cache Handle", records),
    })
}

/// Processor records only carry the handle of their type 7 (cache) record; the size
/// lives there.
fn cache_size(processor: &DmiRecord, key: &str, records: &[DmiRecord]) -> Option<String> {
    let handle = field_value(processor, key)?;
    let cache = records
        .iter()
        .find(|record| record.dmi_type == 7 && record.handle.eq_ignore_ascii_case(&handle))?;
    field_value(cache, "Installed Size")
}

/// Hybrid CPUs get one L2 record per core type, but a processor can only link to one of
/// them. With a single processor every L2 record belongs to it, so they are added up. This
/// does not hold for L3, where firmware repeats the same shared cache for each core type.
fn l2_cache_size(processor: &DmiRecord, records: &[DmiRecord]) -> Option<String> {
    let linked = cache_size(processor, "L2 Cache Handle", records)?;
    let level_2 = records
        .iter()
        .filter(|record| {
            record.dmi_type == 7
                && field_value(record, "Configuration")
                    .is_some_and(|configuration| configuration.contains("Level 2"))
        })
        .collect::<Vec<_>>();
    let processors = records.iter().filter(|record| record.dmi_type == 4).count();
    if processors != 1 || level_2.len() < 2 {
        return Some(linked);
    }
    let total = level_2
        .iter()
        .map(|record| parse_size_bytes(&field_value(record, "Installed Size")?))
        .sum::<Option<u64>>()?;
    Some(format!("{} MiB", total as f64 / (1024.0 * 1024.0)))
}

fn field_value(record: &DmiRecord, key: &str) -> Option<String> {
    record
        .fields
        .iter()
        .find(|field| field.key.eq_ignore_ascii_case(key))
        .map(|field| field.value.trim().to_string())
        .filter(|value| !value.is_empty() && !is_placeholder(value))
}

fn is_placeholder(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        ""
            | "unknown"
            | "not specified"
            | "not provided"
            | "not available"
            | "none"
            | "default string"
            | "00000000"
            | "to be filled by o.e.m."
    )
}

fn parse_smart(device: &str, body: &str) -> Option<SmartInfo> {
    let value: Value = serde_json::from_str(body).ok()?;
    let serial = string(&value, &["serial_number"]);
    let health_passed = value
        .pointer("/smart_status/passed")
        .and_then(Value::as_bool);
    let health_text = health_passed.map(|passed| {
        if passed {
            "PASSED".to_string()
        } else {
            "FAILED".to_string()
        }
    });
    let temperature = value
        .pointer("/temperature/current")
        .and_then(Value::as_f64);
    let power_on_hours = value
        .pointer("/power_on_time/hours")
        .and_then(Value::as_u64);
    let power_cycles = value
        .pointer("/power_cycle_count")
        .and_then(Value::as_u64);

    let nvme = value.get("nvme_smart_health_information_log");
    let percentage_used = nvme
        .and_then(|log| log.get("percentage_used"))
        .and_then(Value::as_f64);
    let data_units_written = nvme
        .and_then(|log| log.get("data_units_written"))
        .and_then(Value::as_u64)
        .map(|units| units.saturating_mul(512_000));
    let media_errors = nvme
        .and_then(|log| log.get("media_errors"))
        .and_then(Value::as_u64);

    let mut reallocated_sectors = None;
    let mut pending_sectors = None;
    let mut uncorrectable_sectors = None;
    let mut ata_written = None;
    let lba_bytes = value
        .pointer("/logical_block_size")
        .and_then(Value::as_u64)
        .unwrap_or(512);
    if let Some(attributes) = value
        .pointer("/ata_smart_attributes/table")
        .and_then(Value::as_array)
    {
        for attribute in attributes {
            let id = attribute.get("id").and_then(Value::as_u64);
            let raw = attribute.pointer("/raw/value").and_then(Value::as_u64);
            match id {
                Some(5) => reallocated_sectors = raw,
                Some(197) => pending_sectors = raw,
                Some(198) => uncorrectable_sectors = raw,
                Some(241) => {
                    let name = attribute.get("name").and_then(Value::as_str).unwrap_or_default();
                    ata_written = raw.and_then(|raw| ata_written_bytes(name, raw, lba_bytes));
                }
                _ => {}
            }
        }
    }

    Some(SmartInfo {
        device: device.to_string(),
        serial,
        health_passed,
        health_text,
        temperature_c: temperature,
        power_on_hours,
        power_cycles,
        percentage_used,
        data_written_bytes: data_units_written.or(ata_written),
        media_errors,
        reallocated_sectors,
        pending_sectors,
        uncorrectable_sectors,
    })
}

/// Attribute 241 has no standard unit: vendors count LBAs, 32 MiB blocks or GiB, and some
/// count NAND writes instead of host writes. smartctl's drive database encodes the unit in
/// the attribute name; an unrecognized one yields no value rather than a wrong one.
fn ata_written_bytes(name: &str, raw: u64, lba_bytes: u64) -> Option<u64> {
    let name = name.to_ascii_lowercase();
    if name.contains("nand") {
        return None;
    }
    let unit = if name.ends_with("_32mib") {
        32 << 20
    } else if name.ends_with("_gib") {
        1 << 30
    } else if name.ends_with("_gb") {
        1_000_000_000
    } else if name.contains("lba") {
        lba_bytes
    } else {
        return None;
    };
    Some(raw.saturating_mul(unit))
}

fn string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELPER_OUTPUT: &str = r#"===DMI===
# dmidecode 3.6
Getting SMBIOS data from sysfs.
SMBIOS 3.6.0 present.

Handle 0x0001, DMI type 1, 27 bytes
System Information
	Manufacturer: ASUSTeK COMPUTER INC.
	Product Name: ASUS TUF Gaming F15
	Version: 1.0
	Serial Number: TESTSERIAL
	UUID: 11111111-2222-3333-4444-555555555555

Handle 0x0011, DMI type 17, 40 bytes
Memory Device
	Total Width: 64 bits
	Size: 8 GB
	Form Factor: SODIMM
	Locator: SODIMM 0
	Type: DDR4
	Speed: 3200 MT/s
	Manufacturer: Samsung
	Serial Number: 00000000
	Part Number: M471A1K43EB1-CWE

Handle 0x0012, DMI type 17, 40 bytes
Memory Device
	Size: No Module Installed
	Locator: SODIMM 1

===SMART:/dev/nvme0n1===
{
  "model_name": "WD PC SN740 SDDPNQD-512G",
  "serial_number": "TESTSN",
  "firmware_version": "73113000",
  "smart_status": { "passed": true },
  "temperature": { "current": 38 },
  "power_on_time": { "hours": 1200 },
  "power_cycle_count": 312,
  "nvme_smart_health_information_log": {
    "percentage_used": 2,
    "data_units_written": 1000,
    "media_errors": 0
  }
}
===SMART:/dev/sda===
{
  "model_name": "Samsung SSD 870 EVO 1TB",
  "serial_number": "ATASN",
  "smart_status": { "passed": false },
  "ata_smart_attributes": {
    "table": [
      { "id": 5, "raw": { "value": 3 } },
      { "id": 197, "raw": { "value": 1 } },
      { "id": 198, "raw": { "value": 0 } },
      { "id": 241, "name": "Total_LBAs_Written", "raw": { "value": 100 } }
    ]
  }
}
===END===
"#;

    #[test]
    fn parses_every_helper_section() {
        let info = parse_helper_output(HELPER_OUTPUT);
        let dmi = info.dmi.as_ref().expect("dmi section");

        assert_eq!(dmi.system.fields.len(), 5);
        assert!(
            dmi.system
                .fields
                .iter()
                .any(|field| field.key == "Product Name" && field.value == "ASUS TUF Gaming F15")
        );

        assert_eq!(dmi.memory_devices.len(), 2);
        assert!(dmi.memory_devices[0].populated);
        assert_eq!(dmi.memory_devices[0].size.as_deref(), Some("8 GB"));
        assert_eq!(dmi.memory_devices[0].serial, None);
        assert!(!dmi.memory_devices[1].populated);

        assert_eq!(info.smart.len(), 2);
        let nvme = &info.smart[0];
        assert_eq!(nvme.device, "/dev/nvme0n1");
        assert_eq!(nvme.health_passed, Some(true));
        assert_eq!(nvme.temperature_c, Some(38.0));
        assert_eq!(nvme.data_written_bytes, Some(512_000_000));
        assert_eq!(nvme.percentage_used, Some(2.0));

        let ata = &info.smart[1];
        assert_eq!(ata.device, "/dev/sda");
        assert_eq!(ata.health_passed, Some(false));
        assert_eq!(ata.reallocated_sectors, Some(3));
        assert_eq!(ata.pending_sectors, Some(1));
        assert_eq!(ata.data_written_bytes, Some(51_200));
        assert_eq!(info.warnings.len(), 1);
    }

    #[test]
    fn resolves_processor_cache_handles_to_sizes() {
        let dmi = parse_dmi(
            "Handle 0x0045, DMI type 7, 27 bytes\n\
             Cache Information\n\
             \tSocket Designation: L2 Cache\n\
             \tMaximum Size: 9728 kB\n\
             \tInstalled Size: 9728 kB\n\
             \n\
             Handle 0x0046, DMI type 7, 27 bytes\n\
             Cache Information\n\
             \tInstalled Size: 24 MB\n\
             \n\
             Handle 0x0047, DMI type 4, 48 bytes\n\
             Processor Information\n\
             \tSocket Designation: U3E1\n\
             \tL2 Cache Handle: 0x0045\n\
             \tL3 Cache Handle: 0x0046\n\
             \n\
             Handle 0x0048, DMI type 4, 48 bytes\n\
             Processor Information\n\
             \tSocket Designation: CPU1\n\
             \tL2 Cache Handle: 0x0099\n\
             \tL3 Cache Handle: Not Provided\n",
        );
        assert_eq!(dmi.processors.len(), 2);
        assert_eq!(dmi.processors[0].l2_cache.as_deref(), Some("9728 kB"));
        assert_eq!(dmi.processors[0].l3_cache.as_deref(), Some("24 MB"));
        assert_eq!(dmi.processors[1].l2_cache, None);
        assert_eq!(dmi.processors[1].l3_cache, None);
    }

    /// Cache records of an i7-13620H (6 P-cores, 4 E-cores), as printed by dmidecode 3.7.
    const HYBRID_CACHES: &str = "\
Handle 0x0036, DMI type 7, 27 bytes
Cache Information
\tConfiguration: Enabled, Not Socketed, Level 2
\tInstalled Size: 7680 KiB

Handle 0x0037, DMI type 7, 27 bytes
Cache Information
\tConfiguration: Enabled, Not Socketed, Level 3
\tInstalled Size: 24 MiB

Handle 0x003A, DMI type 7, 27 bytes
Cache Information
\tConfiguration: Enabled, Not Socketed, Level 2
\tInstalled Size: 2 MiB

Handle 0x003B, DMI type 7, 27 bytes
Cache Information
\tConfiguration: Enabled, Not Socketed, Level 3
\tInstalled Size: 24 MiB

";

    fn processor_record(handle: &str) -> String {
        format!(
            "Handle {handle}, DMI type 4, 48 bytes\nProcessor Information\n\
             \tSocket Designation: U3E1\n\
             \tL2 Cache Handle: 0x003A\n\tL3 Cache Handle: 0x003B\n\n"
        )
    }

    #[test]
    fn adds_up_l2_but_not_l3_across_core_types() {
        let dmi = parse_dmi(&format!("{HYBRID_CACHES}{}", processor_record("0x003C")));
        assert_eq!(dmi.processors[0].l2_cache.as_deref(), Some("9.5 MiB"));
        assert_eq!(dmi.processors[0].l3_cache.as_deref(), Some("24 MiB"));
    }

    #[test]
    fn does_not_pool_l2_between_sockets() {
        let sockets = processor_record("0x003C") + &processor_record("0x003D");
        let dmi = parse_dmi(&format!("{HYBRID_CACHES}{sockets}"));
        assert_eq!(dmi.processors.len(), 2);
        assert_eq!(dmi.processors[0].l2_cache.as_deref(), Some("2 MiB"));
    }

    #[test]
    fn converts_ata_writes_using_the_unit_in_the_attribute_name() {
        let written = |name: &str| ata_written_bytes(name, 1000, 512);
        assert_eq!(written("Total_LBAs_Written"), Some(512_000));
        assert_eq!(written("Host_Writes_32MiB"), Some(1000 * 32 * 1024 * 1024));
        assert_eq!(written("Lifetime_Writes_GiB"), Some(1000 * 1024 * 1024 * 1024));
        assert_eq!(written("Total_Writes_GB"), Some(1_000_000_000_000));
        assert_eq!(ata_written_bytes("Total_LBAs_Written", 1000, 4096), Some(4_096_000));
        for unknown in ["Lifetime_NAND_Prg_GiB", "Nand_Sectors_Written", "Host_Writes", ""] {
            assert_eq!(written(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn ignores_empty_and_invalid_sections() {
        let info = parse_helper_output("===DMI===\n===SMART:/dev/nvme0n1===\n===END===\n");
        assert!(info.smart.is_empty());
        assert!(info.warnings.is_empty());
        assert!(info.dmi.is_some());
    }
}
