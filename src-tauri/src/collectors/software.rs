use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::models::{KeyValue, SoftwareInfo};
use crate::util::{
    command_exists, count_command_lines, first_line, read_clean, read_link_path, read_trim, run_command,
};

pub fn collect() -> SoftwareInfo {
    let os_release = read_os_release();
    let distro_name = os_release
        .get("PRETTY_NAME")
        .or_else(|| os_release.get("NAME"))
        .cloned();
    let distro_id = os_release.get("ID").cloned();
    let distro_version = os_release.get("VERSION_ID").cloned();
    let distro_id_like = os_release.get("ID_LIKE").cloned();

    let (package_manager, package_count) = package_inventory();
    let flatpak_count = if command_exists("flatpak") {
        count_command_lines("flatpak", &["list", "--app", "--columns=application"])
    } else {
        None
    };

    let virtualization = run_command("systemd-detect-virt", &[])
        .filter(|value| value != "none");

    let boot_mode = if Path::new("/sys/firmware/efi").exists() {
        Some("UEFI".to_string())
    } else {
        Some("Legacy BIOS".to_string())
    };

    let extra = ["VARIANT", "VARIANT_ID", "BUILD_ID", "HOME_URL", "DOCUMENTATION_URL"]
        .iter()
        .filter_map(|key| {
            os_release.get(*key).map(|value| KeyValue {
                key: key.to_string(),
                value: value.clone(),
            })
        })
        .collect();

    SoftwareInfo {
        distro_name,
        distro_id,
        distro_version,
        distro_id_like,
        kernel: read_trim("/proc/sys/kernel/osrelease"),
        kernel_build: read_trim("/proc/sys/kernel/version"),
        architecture: Some(std::env::consts::ARCH.to_string()),
        glibc: run_command("getconf", &["GNU_LIBC_VERSION"]),
        systemd: run_command("systemctl", &["--version"]).and_then(|output| first_line(&output)),
        desktop: env_value(&[
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_DESKTOP",
            "DESKTOP_SESSION",
        ]),
        session_type: env_value(&["XDG_SESSION_TYPE"]),
        shell: std::env::var("SHELL").ok().and_then(|value| {
            Path::new(&value)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        }),
        locale: env_value(&["LC_ALL", "LC_MESSAGES", "LANG"]),
        timezone: timezone(),
        package_manager,
        package_count,
        flatpak_count,
        virtualization,
        secure_boot: secure_boot(),
        boot_mode,
        kernel_cmdline: read_trim("/proc/cmdline"),
        extra,
    }
}

fn read_os_release() -> BTreeMap<String, String> {
    let Ok(text) = fs::read_to_string("/etc/os-release") else {
        return BTreeMap::new();
    };
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value
            .trim()
            .trim_matches('"')
            .replace("\\\"", "\"")
            .replace("\\n", "\n");
        values.insert(key.trim().to_string(), value);
    }
    values
}

fn env_value(keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_string())
}

fn timezone() -> Option<String> {
    read_link_path("/etc/localtime")
        .and_then(|target| {
            target
                .split("/zoneinfo/")
                .nth(1)
                .map(str::to_string)
        })
        .or_else(|| read_clean("/etc/timezone"))
        .or_else(|| env_value(&["TZ"]))
}

fn package_inventory() -> (Option<String>, Option<u64>) {
    const MANAGERS: &[(&str, &str, &[&str])] = &[
        ("RPM / dnf", "rpm", &["-qa"]),
        ("DEB / apt", "dpkg-query", &["-W", "-f=${binary:Package}\n"]),
        ("Pacman", "pacman", &["-Qq"]),
    ];
    let counts = MANAGERS
        .iter()
        .filter(|(_, command, _)| command_exists(command))
        .map(|(label, command, args)| (*label, count_command_lines(command, args)))
        .collect::<Vec<_>>();
    native_inventory(&counts)
}

/// Distributions often ship a foreign package tool (rpm on Debian, dpkg on Fedora) with
/// an empty database, so the native manager is the one that owns the most packages.
fn native_inventory(counts: &[(&str, Option<u64>)]) -> (Option<String>, Option<u64>) {
    let mut native: Option<(&str, Option<u64>)> = None;
    for &(label, count) in counts {
        if native.is_none_or(|(_, best)| count > best) {
            native = Some((label, count));
        }
    }
    match native {
        Some((label, count)) => (Some(label.to_string()), count),
        None => (None, None),
    }
}

fn secure_boot() -> Option<bool> {
    if !Path::new("/sys/firmware/efi").exists() {
        return Some(false);
    }
    let entries = fs::read_dir("/sys/firmware/efi/efivars").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("SecureBoot-") {
            let bytes = fs::read(entry.path()).ok()?;
            return bytes.get(4).map(|value| *value == 1);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_package_tools_do_not_hide_the_native_manager() {
        let debian = native_inventory(&[("RPM / dnf", Some(0)), ("DEB / apt", Some(2140))]);
        assert_eq!(debian, (Some("DEB / apt".to_string()), Some(2140)));

        let broken_rpm = native_inventory(&[("RPM / dnf", None), ("DEB / apt", Some(2140))]);
        assert_eq!(broken_rpm.0.as_deref(), Some("DEB / apt"));

        let fedora = native_inventory(&[("RPM / dnf", Some(2348)), ("DEB / apt", Some(0))]);
        assert_eq!(fedora, (Some("RPM / dnf".to_string()), Some(2348)));

        assert_eq!(native_inventory(&[]), (None, None));
    }

    #[test]
    fn an_empty_inventory_counts_as_zero() {
        assert_eq!(count_command_lines("true", &[]), Some(0));
        assert_eq!(count_command_lines("printf", &["a\\n\\nb\\n"]), Some(2));
        assert_eq!(count_command_lines("false", &[]), None);
    }
}
