use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::models::{DisplayOutput, GpuInfo, GraphicsApiInfo, PcieLink};
use crate::util::{
    command_exists, parse_size_bytes, read_link_path, read_trim, read_u64, run_command,
    sorted_dir_names,
};

#[derive(Debug, Default, Clone)]
struct PciDevice {
    address: String,
    class: String,
    description: String,
    vendor_id: Option<String>,
    device_id: Option<String>,
    subsystem: Option<String>,
    driver: Option<String>,
    modules: Vec<String>,
}

pub fn collect() -> Vec<GpuInfo> {
    let devices = pci_devices();
    let gpu_devices = devices
        .into_iter()
        .filter(|device| {
            let class = device.class.to_ascii_lowercase();
            class.contains("vga")
                || class.contains("3d controller")
                || class.contains("display controller")
        })
        .collect::<Vec<_>>();

    let opengl = collect_opengl();
    let vulkan_devices = collect_vulkan();
    let nvidia_memory = if gpu_devices
        .iter()
        .any(|device| device.vendor_id.as_deref() == Some("10de"))
    {
        nvidia_memory_by_address()
    } else {
        HashMap::new()
    };
    let mut result = Vec::new();

    for device in &gpu_devices {
        let base = format!("/sys/bus/pci/devices/{}", device.address);
        let (vendor_name, device_name) =
            split_pci_names(&device.description, device.vendor_id.as_deref());

        let pcie = PcieLink {
            current_speed: read_trim(format!("{base}/current_link_speed")),
            current_width: read_trim(format!("{base}/current_link_width")),
            max_speed: read_trim(format!("{base}/max_link_speed")),
            max_width: read_trim(format!("{base}/max_link_width")),
        };
        // Integrated GPUs report placeholder links (Unknown / width 0 / width 255).
        let pcie = pcie
            .current_speed
            .as_deref()
            .is_some_and(|speed| !speed.eq_ignore_ascii_case("unknown"))
            .then_some(pcie)
            .filter(|link| {
                link.current_width
                    .as_deref()
                    .and_then(|width| width.parse::<u32>().ok())
                    .is_some_and(|width| (1..=64).contains(&width))
            });

        let mut gpu = GpuInfo {
            pci_address: device.address.clone(),
            vendor: vendor_name,
            device: device_name,
            vendor_id: device.vendor_id.clone(),
            device_id: device.device_id.clone(),
            subsystem: device.subsystem.as_deref().map(clean_device_name),
            class: Some(device.class.clone()),
            driver: device.driver.clone(),
            modules: device.modules.clone(),
            vram_bytes: None,
            vram_shared: false,
            pcie,
            displays: Vec::new(),
            opengl: None,
            vulkan: None,
            drm_card: None,
        };

        if let Some(card) = find_drm_card(&device.address) {
            let card_path = format!("/sys/class/drm/{card}");
            gpu.drm_card = Some(card);
            gpu.displays = collect_displays(&card_path);
            gpu.vram_bytes = read_u64(format!("{card_path}/device/mem_info_vram_total"));
        }

        // Each API is attributed by PCI id: on hybrid machines glxinfo only describes the
        // GPU that drives the desktop.
        gpu.opengl = opengl
            .as_ref()
            .filter(|opengl| {
                opengl.belongs_to(gpu.vendor_id.as_deref(), gpu.device_id.as_deref())
            })
            .map(|opengl| opengl.info.clone());
        gpu.vram_shared = is_intel_integrated(gpu.vendor_id.as_deref(), &device.address);
        gpu.vram_bytes = gpu
            .vram_bytes
            .or_else(|| nvidia_memory.get(&device.address).copied())
            .or_else(|| gpu.opengl.as_ref().and_then(|api| api.memory_bytes));
        gpu.vulkan = vulkan_for(
            &vulkan_devices,
            gpu.vendor_id.as_deref(),
            gpu.device_id.as_deref(),
        );

        result.push(gpu);
    }

    result
}

fn pci_devices() -> Vec<PciDevice> {
    let Some(output) = run_command("lspci", &["-Dnnk"]) else {
        return Vec::new();
    };
    let mut devices: Vec<PciDevice> = Vec::new();
    for line in output.lines() {
        if line.starts_with(char::is_whitespace) {
            let trimmed = line.trim();
            if let Some(device) = devices.last_mut() {
                if let Some(value) = trimmed.strip_prefix("Subsystem:") {
                    device.subsystem = Some(value.trim().to_string());
                } else if let Some(value) = trimmed.strip_prefix("Kernel driver in use:") {
                    device.driver = Some(value.trim().to_string());
                } else if let Some(value) = trimmed.strip_prefix("Kernel modules:") {
                    device.modules = value
                        .split(',')
                        .map(|module| module.trim().to_string())
                        .filter(|module| !module.is_empty())
                        .collect();
                }
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Some((address, rest)) = line.split_once(' ') else {
            continue;
        };
        if !address.contains(':') {
            continue;
        }
        let Some((class, description)) = rest.split_once(": ") else {
            continue;
        };
        let class = class
            .split(" [")
            .next()
            .unwrap_or(class)
            .trim()
            .to_string();
        let ids = extract_pci_ids(description);
        let (vendor_id, device_id) = ids
            .map(|(vendor, device)| (Some(vendor), Some(device)))
            .unwrap_or((None, None));
        devices.push(PciDevice {
            address: address.to_string(),
            class,
            description: description.to_string(),
            vendor_id,
            device_id,
            subsystem: None,
            driver: None,
            modules: Vec::new(),
        });
    }
    devices
}

fn extract_pci_ids(description: &str) -> Option<(String, String)> {
    let start = description.rfind('[')?;
    let end = description[start..].find(']')? + start;
    let ids = &description[start + 1..end];
    let (vendor, device) = ids.split_once(':')?;
    if vendor.len() == 4 && device.len() == 4 {
        Some((vendor.to_ascii_lowercase(), device.to_ascii_lowercase()))
    } else {
        None
    }
}

fn split_pci_names(description: &str, vendor_id: Option<&str>) -> (Option<String>, Option<String>) {
    let known_vendor = vendor_id.and_then(|id| match id {
        "8086" => Some("Intel"),
        "1002" => Some("AMD"),
        "10de" => Some("NVIDIA"),
        "1af4" => Some("Red Hat"),
        "1b36" => Some("QEMU"),
        "15ad" => Some("VMware"),
        "80ee" => Some("VirtualBox"),
        "1234" => Some("Bochs"),
        _ => None,
    });
    if let Some(vendor) = known_vendor {
        let device = match vendor {
            "Intel" => description.strip_prefix("Intel Corporation "),
            "NVIDIA" => description.strip_prefix("NVIDIA Corporation "),
            "AMD" => description
                .strip_prefix("Advanced Micro Devices, Inc. [AMD/ATI] ")
                .or_else(|| description.strip_prefix("Advanced Micro Devices, Inc. [AMD] ")),
            _ => None,
        };
        return (
            Some(vendor.to_string()),
            Some(clean_device_name(device.unwrap_or(description))),
        );
    }
    (None, Some(clean_device_name(description)))
}

pub fn clean_device_name(description: &str) -> String {
    let mut name = description.trim();
    if let Some(start) = name.rfind(" (rev ") {
        if name[start..].ends_with(')') {
            name = name[..start].trim();
        }
    }
    if let Some(start) = name.rfind(" [") {
        if name[start..].ends_with(']') {
            name = name[..start].trim();
        }
    }
    name.to_string()
}

fn find_drm_card(pci_address: &str) -> Option<String> {
    for name in sorted_dir_names("/sys/class/drm") {
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let device_path = format!("/sys/class/drm/{name}/device");
        if let Some(target) = read_link_path(&device_path) {
            if target.ends_with(pci_address) || target.contains(pci_address) {
                return Some(name);
            }
        }
    }
    None
}

fn collect_displays(card_path: &str) -> Vec<DisplayOutput> {
    let card_name = Path::new(card_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut displays = Vec::new();
    let parent = format!("/sys/class/drm");
    for name in sorted_dir_names(&parent) {
        if !name.starts_with(&format!("{card_name}-")) {
            continue;
        }
        let base = format!("{parent}/{name}");
        let Some(status) = read_trim(format!("{base}/status")) else {
            continue;
        };
        let modes = read_trim(format!("{base}/modes"))
            .map(|modes| {
                // The kernel repeats a resolution once per refresh rate.
                let mut seen = HashSet::new();
                modes
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .filter(|line| seen.insert(line.to_string()))
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // The kernel sorts the preferred mode first.
        let preferred_mode = modes.first().cloned();
        let (monitor_name, size_cm) = read_edid(&format!("{base}/edid"));
        displays.push(DisplayOutput {
            connector: name
                .strip_prefix(&format!("{card_name}-"))
                .unwrap_or(&name)
                .to_string(),
            status,
            preferred_mode,
            modes,
            monitor_name,
            size_cm,
        });
    }
    displays
}

fn read_edid(path: &str) -> (Option<String>, Option<String>) {
    let Ok(bytes) = fs::read(path) else {
        return (None, None);
    };
    if bytes.len() < 128 || &bytes[0..8] != b"\x00\xff\xff\xff\xff\xff\xff\x00" {
        return (None, None);
    }
    let mut name = None;
    for offset in [54usize, 72, 90, 108] {
        if bytes.len() < offset + 18 {
            continue;
        }
        let block = &bytes[offset..offset + 18];
        if block[0] != 0 || block[1] != 0 || block[2] != 0 {
            continue;
        }
        if block[3] == 0xfc {
            let raw = &block[5..18];
            let text = String::from_utf8_lossy(raw)
                .trim_matches(|ch: char| ch == '\n' || ch == '\r' || ch == '\0' || ch == ' ')
                .to_string();
            if !text.is_empty() {
                name = Some(text);
            }
        }
    }
    let size = if bytes[21] > 0 && bytes[22] > 0 {
        Some(format!("{} × {} cm", bytes[21], bytes[22]))
    } else {
        None
    };
    (name, size)
}

#[derive(Debug, Clone)]
struct OpenGl {
    /// PCI ids, reported by Mesa but not by NVIDIA's own driver.
    ids: Option<(u32, u32)>,
    info: GraphicsApiInfo,
}

impl OpenGl {
    fn belongs_to(&self, vendor_id: Option<&str>, device_id: Option<&str>) -> bool {
        let Some(vendor) = vendor_id.and_then(parse_hex_id) else {
            return false;
        };
        if let Some(ids) = self.ids {
            return Some(ids) == device_id.and_then(parse_hex_id).map(|device| (vendor, device));
        }
        let name = self.info.vendor.as_deref().unwrap_or_default().to_ascii_lowercase();
        match vendor {
            0x10de => name.contains("nvidia"),
            0x1002 => name.contains("amd") || name.contains("ati "),
            0x8086 => name.contains("intel"),
            _ => false,
        }
    }
}

fn collect_opengl() -> Option<OpenGl> {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return None;
    }
    if !command_exists("glxinfo") {
        return None;
    }
    run_command("glxinfo", &["-B"]).map(|output| parse_opengl(&output))
}

fn parse_opengl(output: &str) -> OpenGl {
    let mut values: HashMap<String, String> = HashMap::new();
    for line in output.lines() {
        if let Some((key, value)) = line.split_once(':') {
            values.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    let vendor = values
        .get("OpenGL vendor string")
        .or_else(|| values.get("Vendor"))
        .cloned();
    let renderer = values
        .get("OpenGL renderer string")
        .or_else(|| values.get("Device"))
        .cloned();
    let api_version = values
        .get("OpenGL version string")
        .or_else(|| values.get("Max core profile version"))
        .cloned();
    let version = values.get("Version").cloned();
    let memory_bytes = values
        .get("Video memory")
        .and_then(|value| parse_size_bytes(value));
    let unified_memory = values
        .get("Unified memory")
        .map(|value| value.eq_ignore_ascii_case("yes"));
    // "Vendor: Intel (0x8086)", "Device: Mesa Intel(R) Graphics (RPL-P) (0xa7a8)"
    let trailing_id = |key: &str| {
        let (_, id) = values.get(key)?.rsplit_once("(0x")?;
        parse_hex_id(id.strip_suffix(')')?)
    };
    OpenGl {
        ids: trailing_id("Vendor").zip(trailing_id("Device")),
        info: GraphicsApiInfo {
            name: "OpenGL".to_string(),
            vendor,
            renderer,
            version,
            api_version,
            memory_bytes,
            unified_memory,
        },
    }
}

/// Intel's integrated GPU always sits on the root bus; Arc cards are behind a PCIe port
/// and have their own memory.
fn is_intel_integrated(vendor_id: Option<&str>, pci_address: &str) -> bool {
    vendor_id == Some("8086") && pci_address.split(':').nth(1) == Some("00")
}

#[derive(Debug, Default, Clone)]
struct VulkanDevice {
    vendor_id: Option<u32>,
    device_id: Option<u32>,
    name: Option<String>,
    driver_version: Option<String>,
    api_version: Option<String>,
}

fn collect_vulkan() -> Vec<VulkanDevice> {
    if !command_exists("vulkaninfo") {
        return Vec::new();
    }
    run_command("vulkaninfo", &["--summary"])
        .map(|output| parse_vulkan_devices(&output))
        .unwrap_or_default()
}

/// Splits the summary into its "GPUn:" blocks. Besides the real GPUs it usually lists
/// llvmpipe, Mesa's CPU renderer.
fn parse_vulkan_devices(output: &str) -> Vec<VulkanDevice> {
    let mut devices: Vec<VulkanDevice> = Vec::new();
    for line in output.lines().map(str::trim) {
        if line
            .strip_prefix("GPU")
            .and_then(|rest| rest.strip_suffix(':'))
            .is_some_and(|index| index.parse::<u32>().is_ok())
        {
            devices.push(VulkanDevice::default());
            continue;
        }
        let (Some(device), Some((key, value))) = (devices.last_mut(), line.split_once('=')) else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "vendorID" => device.vendor_id = parse_hex_id(value),
            "deviceID" => device.device_id = parse_hex_id(value),
            "deviceName" => device.name = Some(value.to_string()),
            "driverInfo" if !value.is_empty() => device.driver_version = Some(value.to_string()),
            "apiVersion" => device.api_version = Some(value.to_string()),
            _ => {}
        }
    }
    devices
}

fn parse_hex_id(value: &str) -> Option<u32> {
    u32::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}

fn vulkan_for(
    devices: &[VulkanDevice],
    vendor_id: Option<&str>,
    device_id: Option<&str>,
) -> Option<GraphicsApiInfo> {
    let vendor_id = parse_hex_id(vendor_id?)?;
    let device_id = parse_hex_id(device_id?)?;
    let device = devices.iter().find(|device| {
        device.vendor_id == Some(vendor_id) && device.device_id == Some(device_id)
    })?;
    Some(GraphicsApiInfo {
        name: "Vulkan".to_string(),
        vendor: None,
        renderer: device.name.clone(),
        version: device.driver_version.clone(),
        api_version: device.api_version.clone(),
        memory_bytes: None,
        unified_memory: None,
    })
}

fn nvidia_memory_by_address() -> HashMap<String, u64> {
    if !command_exists("nvidia-smi") {
        return HashMap::new();
    }
    run_command(
        "nvidia-smi",
        &[
            "--query-gpu=pci.bus_id,memory.total",
            "--format=csv,noheader,nounits",
        ],
    )
    .map(|output| parse_nvidia_memory(&output))
    .unwrap_or_default()
}

fn parse_nvidia_memory(output: &str) -> HashMap<String, u64> {
    output
        .lines()
        .filter_map(|line| {
            let (address, mebibytes) = line.split_once(',')?;
            let mebibytes = mebibytes.trim().parse::<u64>().ok()?;
            Some((normalize_pci_address(address)?, mebibytes * 1024 * 1024))
        })
        .collect()
}

/// nvidia-smi prints "00000000:0A:00.0"; sysfs and lspci use "0000:0a:00.0".
pub fn normalize_pci_address(address: &str) -> Option<String> {
    let (domain, rest) = address.trim().split_once(':')?;
    let domain = u32::from_str_radix(domain, 16).ok()?;
    Some(format!("{domain:04x}:{}", rest.to_ascii_lowercase()))
}

pub fn drm_card_paths() -> Vec<(String, String)> {
    let mut values = Vec::new();
    for name in sorted_dir_names("/sys/class/drm") {
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let device = format!("/sys/class/drm/{name}/device");
        if let Some(target) = read_link_path(&device) {
            let address = PathBuf::from(target)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            values.push((address, name));
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_pci_ids_and_revisions_from_names() {
        let (vendor, device) = split_pci_names(
            "Intel Corporation Raptor Lake-P [UHD Graphics] [8086:a7a8] (rev 04)",
            Some("8086"),
        );
        assert_eq!(vendor.as_deref(), Some("Intel"));
        assert_eq!(device.as_deref(), Some("Raptor Lake-P [UHD Graphics]"));

        let (vendor, device) = split_pci_names(
            "Advanced Micro Devices, Inc. [AMD/ATI] Navi 23 [Radeon RX 6600/6600 XT/6600M] [1002:73ff] (rev c7)",
            Some("1002"),
        );
        assert_eq!(vendor.as_deref(), Some("AMD"));
        assert_eq!(
            device.as_deref(),
            Some("Navi 23 [Radeon RX 6600/6600 XT/6600M]")
        );
    }

    const VULKAN_SUMMARY: &str = "\
Instance Extensions: count = 24
Devices:
========
GPU0:
\tapiVersion         = 1.4.363
\tdriverVersion      = 26.3.2
\tvendorID           = 0x8086
\tdeviceID           = 0xa7a8
\tdeviceType         = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
\tdeviceName         = Intel(R) Graphics (RPL-P)
\tdriverName         = Intel open-source Mesa driver
\tdriverInfo         = Mesa 26.3.2
GPU1:
\tapiVersion         = 1.4.312
\tvendorID           = 0x10de
\tdeviceID           = 0x28e0
\tdeviceType         = PHYSICAL_DEVICE_TYPE_DISCRETE_GPU
\tdeviceName         = NVIDIA GeForce RTX 4060 Laptop GPU
\tdriverName         = NVIDIA
GPU2:
\tapiVersion         = 1.4.363
\tvendorID           = 0x10005
\tdeviceID           = 0x0000
\tdeviceType         = PHYSICAL_DEVICE_TYPE_CPU
\tdeviceName         = llvmpipe (LLVM 23.1.6, 256 bits)
\tdriverName         = llvmpipe
";

    #[test]
    fn matches_each_gpu_to_its_own_vulkan_device() {
        let devices = parse_vulkan_devices(VULKAN_SUMMARY);
        assert_eq!(devices.len(), 3);

        let intel = vulkan_for(&devices, Some("8086"), Some("a7a8")).expect("intel");
        assert_eq!(intel.renderer.as_deref(), Some("Intel(R) Graphics (RPL-P)"));
        assert_eq!(intel.version.as_deref(), Some("Mesa 26.3.2"));
        assert_eq!(intel.api_version.as_deref(), Some("1.4.363"));

        let nvidia = vulkan_for(&devices, Some("10de"), Some("28e0")).expect("nvidia");
        assert_eq!(
            nvidia.renderer.as_deref(),
            Some("NVIDIA GeForce RTX 4060 Laptop GPU")
        );
    }

    #[test]
    fn does_not_attribute_software_vulkan_to_a_gpu() {
        let devices = parse_vulkan_devices(VULKAN_SUMMARY);
        assert!(vulkan_for(&devices, Some("1002"), Some("73ff")).is_none());
        assert!(vulkan_for(&devices, None, None).is_none());
    }

    const MESA_GLXINFO: &str = "\
name of display: :0
Extended renderer info (GLX_MESA_query_renderer):
    Vendor: Intel (0x8086)
    Device: Mesa Intel(R) Graphics (RPL-P) (0xa7a8)
    Version: 26.3.2
    Video memory: 7567MB
    Unified memory: yes
OpenGL vendor string: Intel
OpenGL renderer string: Mesa Intel(R) Graphics (RPL-P)
OpenGL version string: 4.6 (Compatibility Profile) Mesa 26.3.2
";

    #[test]
    fn opengl_is_attributed_only_to_the_gpu_that_renders() {
        let mesa = parse_opengl(MESA_GLXINFO);
        assert_eq!(mesa.ids, Some((0x8086, 0xa7a8)));
        assert_eq!(mesa.info.memory_bytes, Some(7567 * 1024 * 1024));
        assert!(mesa.belongs_to(Some("8086"), Some("a7a8")));
        assert!(!mesa.belongs_to(Some("10de"), Some("28e0")));
        assert!(!mesa.belongs_to(Some("8086"), Some("56a0")));
        assert!(!mesa.belongs_to(None, None));

        let nvidia = parse_opengl(
            "OpenGL vendor string: NVIDIA Corporation\n\
             OpenGL renderer string: NVIDIA GeForce RTX 4060 Laptop GPU/PCIe/SSE2\n",
        );
        assert_eq!(nvidia.ids, None);
        assert!(nvidia.belongs_to(Some("10de"), Some("28e0")));
        assert!(!nvidia.belongs_to(Some("8086"), Some("a7a8")));

        let software = parse_opengl(
            "    Vendor: Mesa (0xffffffff)\n    Device: llvmpipe (LLVM 23.1.6) (0xffffffff)\n",
        );
        assert!(!software.belongs_to(Some("8086"), Some("a7a8")));
    }

    #[test]
    fn only_root_bus_intel_gpus_share_system_memory() {
        assert!(is_intel_integrated(Some("8086"), "0000:00:02.0"));
        assert!(!is_intel_integrated(Some("8086"), "0000:03:00.0"));
        assert!(!is_intel_integrated(Some("10de"), "0000:00:02.0"));
    }

    #[test]
    fn nvidia_memory_is_keyed_by_sysfs_address() {
        let memory = parse_nvidia_memory("00000000:01:00.0, 8188\n00000000:0A:00.0, 24564\n");
        assert_eq!(memory.get("0000:01:00.0"), Some(&(8188 * 1024 * 1024)));
        assert_eq!(memory.get("0000:0a:00.0"), Some(&(24564 * 1024 * 1024)));
        assert_eq!(
            normalize_pci_address("00010000:E1:00.0").as_deref(),
            Some("10000:e1:00.0")
        );
    }

    #[test]
    fn cleans_names_with_and_without_a_revision() {
        for suffix in ["", " (rev 15)"] {
            assert_eq!(
                clean_device_name(&format!("Realtek RTL8111 Ethernet Controller [10ec:8168]{suffix}")),
                "Realtek RTL8111 Ethernet Controller"
            );
        }
    }
}
