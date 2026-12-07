// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (BsodAdvisor.cs, MiniDumpParser.GetDriverKind, KernelDumpParser.DescribeBugCheck)
// © Paul Chirilă — unofficial Rust port.
//
//! Interpretation of a blue screen: short meaning, likely area and recommended steps.
//! It is guidance, not a certain diagnosis.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    Other,
    Video,
    Network,
    Storage,
    Usb,
    Audio,
    Kernel,
}

impl DriverKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "other" => Some(Self::Other),
            "video" => Some(Self::Video),
            "network" => Some(Self::Network),
            "storage" => Some(Self::Storage),
            "usb" => Some(Self::Usb),
            "audio" => Some(Self::Audio),
            "kernel" => Some(Self::Kernel),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Video / GPU",
            Self::Network => "Network",
            Self::Storage => "Storage",
            Self::Usb => "USB",
            Self::Audio => "Audio",
            Self::Kernel => "Windows Kernel",
            Self::Other => "Other",
        }
    }
}

/// Approximate area from a driver file name. Best effort, not authoritative.
pub fn driver_kind(module: &str) -> DriverKind {
    let n = module.to_ascii_lowercase();
    if n.is_empty() {
        return DriverKind::Other;
    }
    const VIDEO: &[&str] = &["nvlddmkm", "atikmpag", "atikmdag", "igdkmd", "dxgkrnl", "dxgmms", "amdkmdag", "nvkflt"];
    const NETWORK: &[&str] = &[
        "netwtw", "rtwlane", "rt640", "rt630", "athw", "iwlwifi", "bcmwl", "e1d", "e1r", "e1i", "l1c63", "ndis", "tcpip",
        "wfplwfs",
    ];
    const STORAGE: &[&str] = &[
        "storahci", "stornvme", "storport", "iastor", "nvme", "disk.sys", "sdbus", "sdport", "ntfs.sys", "fastfat", "exfat",
        "volmgr", "partmgr", "classpnp",
    ];
    const USB: &[&str] = &["usbxhci", "usbhub", "usbport", "usbehci", "ucx01000", "hidclass", "hidusb"];
    const AUDIO: &[&str] = &["hdaudio", "hdaudbus", "rtkvhd", "portcls"];
    let has = |list: &[&str]| list.iter().any(|k| n.contains(k));
    if has(VIDEO) {
        DriverKind::Video
    } else if has(NETWORK) {
        DriverKind::Network
    } else if has(STORAGE) {
        DriverKind::Storage
    } else if has(USB) {
        DriverKind::Usb
    } else if has(AUDIO) {
        DriverKind::Audio
    } else if n.starts_with("nt") || n.starts_with("hal.") {
        DriverKind::Kernel
    } else {
        DriverKind::Other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Stress,
    Ram,
    Storage,
    Drivers,
    Power,
    Tools,
}

#[derive(Debug, Clone)]
pub struct Advice {
    pub area: &'static str,
    pub summary: String,
    pub steps: Vec<String>,
    pub page: Option<Page>,
}

fn adv(area: &'static str, summary: impl Into<String>, steps: Vec<String>, page: Option<Page>) -> Advice {
    Advice { area, summary: summary.into(), steps, page }
}

/// `bug_check_name`: STOP code name (e.g. MEMORY_MANAGEMENT), may also contain the hex code.
/// `culprit_kind`: area name of the suspected driver ("Video", "Network", ...); empty = inferred from `culprit`.
/// `culprit`: file of the suspected driver. `culprit_is_generic`: the driver found is the kernel itself.
pub fn advise(bug_check_name: &str, culprit_kind: Option<&str>, culprit: Option<&str>, culprit_is_generic: bool) -> Advice {
    let name = bug_check_name.to_ascii_uppercase();
    let drv: String = match culprit {
        Some(c) if !c.trim().is_empty() && !culprit_is_generic => c.to_string(),
        _ => String::new(),
    };
    let has = |keys: &[&str]| keys.iter().any(|k| name.contains(k));

    let kind = match culprit_kind.filter(|k| !k.trim().is_empty()).and_then(DriverKind::parse) {
        Some(k) => k,
        None => match culprit {
            Some(c) if !c.trim().is_empty() => driver_kind(c),
            _ => DriverKind::Other,
        },
    };
    let s = |x: &str| x.to_string();

    if has(&["MANUALLY_INITIATED"]) {
        return adv(
            "Manual crash",
            "This crash was triggered on purpose (keyboard shortcut or a tool) — it is not a failure.",
            vec![s("Nothing to fix."), s("If nobody triggered it, check for software that forces crash dumps.")],
            None,
        );
    }
    if has(&["VIDEO_", "THREAD_STUCK_IN_DEVICE_DRIVER"]) || kind == DriverKind::Video {
        return adv(
            "Graphics card / driver",
            "The graphics driver stopped responding or crashed.",
            vec![
                s("Reinstall the graphics driver cleanly (uninstall the old one first, e.g. with DDU)."),
                s("Check GPU temperature under load (Temp & Stress)."),
                s("Remove any GPU overclock; on laptops, clean the cooling system."),
            ],
            Some(Page::Stress),
        );
    }
    if has(&[
        "WHEA_UNCORRECTABLE",
        "MACHINE_CHECK",
        "CLOCK_WATCHDOG",
        "UNEXPECTED_KERNEL_MODE_TRAP",
        "DATA_BUS_ERROR",
        "NMI_HARDWARE_FAILURE",
    ]) {
        return adv(
            "Hardware (CPU / memory / power)",
            "The processor or another component reported an error it could not recover from.",
            vec![
                s("Disable overclocking and XMP/EXPO in BIOS, then test again."),
                s("Check CPU temperatures under load (Temp & Stress → CPU stress)."),
                s("Update the BIOS; test with another power supply if crashes happen under load."),
            ],
            Some(Page::Stress),
        );
    }
    if has(&["MEMORY_MANAGEMENT", "PFN_LIST_CORRUPT", "BAD_POOL", "POOL_CORRUPTION", "FAULTY_HARDWARE_CORRUPTED_PAGE"])
        || (has(&["PAGE_FAULT_IN_NONPAGED_AREA"]) && drv.is_empty())
    {
        return adv(
            "Memory (RAM)",
            "Windows found corrupted data in memory — often faulty RAM, sometimes a driver.",
            vec![
                s("Run the RAM test (RAM Memory page) or Windows Memory Diagnostic."),
                s("Disable XMP/EXPO; if there are 2+ modules, test them one at a time."),
                if drv.is_empty() {
                    s("Update chipset and storage drivers.")
                } else {
                    format!("Update or remove the driver {drv}.")
                },
            ],
            Some(Page::Ram),
        );
    }
    if has(&[
        "KERNEL_DATA_INPAGE",
        "UNEXPECTED_STORE",
        "NTFS_FILE_SYSTEM",
        "FAT_FILE_SYSTEM",
        "INACCESSIBLE_BOOT_DEVICE",
        "CRITICAL_OBJECT_TERMINATION",
    ]) || (has(&["DPC_WATCHDOG"]) && (drv.is_empty() || kind == DriverKind::Storage))
        || kind == DriverKind::Storage
    {
        return adv(
            "Disk / storage",
            "Windows could not read or write data on the disk in time.",
            vec![
                s("Check disk health (Storage → SMART)."),
                s("Check the SATA cable / M.2 seating; update the SSD firmware."),
                s("Run chkdsk /f on the system drive."),
            ],
            Some(Page::Storage),
        );
    }
    let drv_paren = if drv.is_empty() { String::new() } else { format!(" ({drv})") };
    if kind == DriverKind::Network || has(&["BUGCODE_NDIS"]) {
        return adv(
            "Network driver",
            format!("A network driver{drv_paren} caused the crash."),
            vec![
                s("Update the network (Wi-Fi / Ethernet) driver from the laptop or board manufacturer."),
                s("If it started after an update, roll the driver back (Drivers page)."),
                s("Disable VPN / firewall software temporarily to test."),
            ],
            Some(Page::Drivers),
        );
    }
    if kind == DriverKind::Usb || has(&["BUGCODE_USB"]) {
        return adv(
            "USB device / driver",
            format!("A USB device or its driver{drv_paren} caused the crash."),
            vec![
                s("Unplug USB devices (hubs, docks, adapters) and see if the crashes stop."),
                s("Update the chipset and USB controller drivers."),
                s("Try another port or cable for the device that was in use."),
            ],
            Some(Page::Drivers),
        );
    }
    if has(&["DRIVER_POWER_STATE_FAILURE", "INTERNAL_POWER_ERROR"]) {
        return adv(
            "Sleep / power transition",
            if drv.is_empty() {
                s("A driver did not answer while the PC was going to sleep or waking up.")
            } else {
                format!("The driver {drv} did not answer while the PC was going to sleep or waking up.")
            },
            vec![
                if drv.is_empty() {
                    s("Update the chipset, network and graphics drivers.")
                } else {
                    format!("Update the driver {drv}.")
                },
                s("Turn off Fast Startup and test again (Power page)."),
                s("Unplug devices that are connected during sleep (USB, docks) to find the one involved."),
            ],
            Some(Page::Power),
        );
    }
    if has(&["ACPI_BIOS"]) {
        return adv(
            "BIOS / firmware",
            "The BIOS gave Windows invalid power-management (ACPI) data.",
            vec![
                s("Update the BIOS / UEFI from the manufacturer."),
                s("Load the BIOS default settings."),
                s("If it started after a hardware change, undo the change and test again."),
            ],
            None,
        );
    }
    if (has(&["CRITICAL_PROCESS_DIED", "SYSTEM_SERVICE_EXCEPTION"]) && drv.is_empty())
        || has(&["REGISTRY_ERROR", "BAD_SYSTEM_CONFIG_INFO"])
    {
        return adv(
            "Windows system files",
            "A critical Windows component stopped unexpectedly or its data is damaged.",
            vec![
                s("Run sfc /scannow and DISM /RestoreHealth (Tools → Repair Windows)."),
                s("Check the disk health (Storage → SMART)."),
                s("Uninstall recently added software or updates."),
            ],
            Some(Page::Tools),
        );
    }
    if has(&[
        "KERNEL_SECURITY_CHECK",
        "KERNEL_MODE_HEAP_CORRUPTION",
        "CRITICAL_STRUCTURE_CORRUPTION",
        "ATTEMPTED_EXECUTE_OF_NOEXECUTE",
    ]) && drv.is_empty()
    {
        return adv(
            "Driver or memory",
            "Windows found damaged data inside the kernel — a faulty driver or faulty RAM.",
            vec![
                s("Update the drivers (chipset, graphics, network, storage)."),
                s("Run the RAM test (RAM Memory page)."),
                s("Uninstall low-level tools installed recently (antivirus, tuning or RGB utilities)."),
            ],
            Some(Page::Ram),
        );
    }
    if has(&[
        "IRQL",
        "KMODE_EXCEPTION",
        "KERNEL_MODE_EXCEPTION",
        "SYSTEM_THREAD_EXCEPTION",
        "SYSTEM_SERVICE_EXCEPTION",
        "DRIVER_",
        "PAGE_FAULT_IN_NONPAGED_AREA",
        "KERNEL_SECURITY_CHECK",
        "KERNEL_MODE_HEAP_CORRUPTION",
        "CRITICAL_STRUCTURE_CORRUPTION",
        "ATTEMPTED_",
        "DPC_WATCHDOG",
        "FLTMGR",
    ]) || !drv.is_empty()
    {
        return adv(
            "Driver",
            if drv.is_empty() {
                s("A driver most likely caused the crash.")
            } else {
                format!("The driver {drv} most likely caused the crash.")
            },
            vec![
                if drv.is_empty() {
                    s("Update the drivers (chipset, graphics, network, storage).")
                } else {
                    format!("Update, roll back or uninstall the driver {drv}.")
                },
                s("If crashes started recently, check what was installed around that date."),
                s("If it keeps happening with different drivers, test RAM and disk."),
            ],
            Some(Page::Drivers),
        );
    }
    adv(
        "Unknown",
        "The cause could not be narrowed down from this dump.",
        vec![
            s("Install pending Windows updates and update the drivers."),
            s("Test RAM (RAM Memory page) and disk health (Storage page)."),
            s("Analyze the dump with WinDbg for the full stack."),
        ],
        None,
    )
}

/// Bug check code → name and short English meaning (Microsoft Bug Check Code Reference).
pub fn describe_bugcheck(code: u32) -> (String, &'static str) {
    let (n, d) = match code {
        0x0A => ("IRQL_NOT_LESS_OR_EQUAL", "A driver accessed paged memory at too high an IRQL — typically a faulty driver."),
        0x1A => ("MEMORY_MANAGEMENT", "Serious memory-management error — often faulty RAM or a driver."),
        0x1E => ("KMODE_EXCEPTION_NOT_HANDLED", "An exception in the kernel was not handled — driver or incompatibility."),
        0x24 => ("NTFS_FILE_SYSTEM", "Error in the NTFS driver — check the disk (chkdsk) and SATA cables."),
        0x27 => ("RDR_FILE_SYSTEM", "Error in the network file redirector (SMB)."),
        0x2E => ("DATA_BUS_ERROR", "Memory parity error — almost certainly faulty RAM / hardware."),
        0x34 => ("CACHE_MANAGER", "Error in the cache manager — usually not enough pool memory."),
        0x35 => ("NO_MORE_IRP_STACK_LOCATIONS", "A driver sent an IRP with too small a stack — faulty driver."),
        0x3B => ("SYSTEM_SERVICE_EXCEPTION", "Exception in a system service — often the graphics driver or antivirus."),
        0x44 => ("MULTIPLE_IRP_COMPLETE_REQUESTS", "A driver completed the same IRP twice — a driver bug."),
        0x4E => ("PFN_LIST_CORRUPT", "The physical page list is corrupted — faulty RAM or a driver writing out of bounds."),
        0x50 => ("PAGE_FAULT_IN_NONPAGED_AREA", "Invalid memory access in the kernel — faulty driver, RAM or antivirus."),
        0x51 => ("REGISTRY_ERROR", "Registry error — damaged hive or a disk problem."),
        0x7A => ("KERNEL_DATA_INPAGE_ERROR", "A page could not be read from the paging file — disk, cable or controller."),
        0x7B => ("INACCESSIBLE_BOOT_DEVICE", "Windows can no longer see its boot disk — SATA mode changed in BIOS, or disk failure."),
        0x7E => ("SYSTEM_THREAD_EXCEPTION_NOT_HANDLED", "Unhandled exception in a system thread — the named driver is the usual suspect."),
        0x7F => ("UNEXPECTED_KERNEL_MODE_TRAP", "Unexpected trap in the kernel (often a double fault) — overclock, RAM or hardware."),
        0x80 => ("NMI_HARDWARE_FAILURE", "Non-maskable hardware interrupt — hardware failure reported by the board."),
        0x8E => ("KERNEL_MODE_EXCEPTION_NOT_HANDLED", "Unhandled kernel exception — typically a faulty driver."),
        0x9F => ("DRIVER_POWER_STATE_FAILURE", "A driver blocked a power transition (sleep / resume)."),
        0xA5 => ("ACPI_BIOS_ERROR", "The ACPI BIOS reports invalid data — update the BIOS."),
        0xB8 => ("ATTEMPTED_SWITCH_FROM_DPC", "Illegal context switch from a DPC — driver bug."),
        0xBE => ("ATTEMPTED_WRITE_TO_READONLY_MEMORY", "A driver wrote to read-only memory — faulty driver."),
        0xC2 => ("BAD_POOL_CALLER", "Wrong pool allocation / free — faulty driver."),
        0xC4 => ("DRIVER_VERIFIER_DETECTED_VIOLATION", "Driver Verifier caught a driver misbehaving."),
        0xC5 => ("DRIVER_CORRUPTED_EXPOOL", "Pool corrupted by a driver writing after free."),
        0xC9 => ("DRIVER_VERIFIER_IOMANAGER_VIOLATION", "Driver Verifier: I/O manager violation."),
        0xD1 => ("DRIVER_IRQL_NOT_LESS_OR_EQUAL", "A driver accessed paged memory at high IRQL — the named driver is the suspect."),
        0xDE => ("POOL_CORRUPTION_IN_FILE_AREA", "Pool corruption in the file area."),
        0xE1 => ("WORKER_THREAD_RETURNED_AT_BAD_IRQL", "A worker thread returned at the wrong IRQL — faulty driver."),
        0xE2 => ("MANUALLY_INITIATED_CRASH", "Crash triggered manually (CrashOnCtrlScroll) — not a failure."),
        0xEF => ("CRITICAL_PROCESS_DIED", "A critical Windows process died — damaged system files or disk."),
        0xF4 => ("CRITICAL_OBJECT_TERMINATION", "A critical object ended unexpectedly — often a dying disk / SSD."),
        0xF5 => ("FLTMGR_FILE_SYSTEM", "Error in the Filter Manager — usually an antivirus filter."),
        0xFC => ("ATTEMPTED_EXECUTE_OF_NOEXECUTE_MEMORY", "Code executed from non-executable memory — faulty driver."),
        0xFE => ("BUGCODE_USB_DRIVER", "Error in the USB driver — faulty USB device, hub or driver."),
        0x109 => ("CRITICAL_STRUCTURE_CORRUPTION", "PatchGuard: the kernel was modified — illegal driver or faulty RAM."),
        0x116 => ("VIDEO_TDR_FAILURE", "The graphics card stopped responding and the reset failed — GPU driver or card."),
        0x117 => ("VIDEO_TDR_TIMEOUT_DETECTED", "Graphics reset timeout (TDR) — GPU driver or overheating."),
        0x119 => ("VIDEO_SCHEDULER_INTERNAL_ERROR", "Internal error in the video scheduler — GPU driver."),
        0x124 => ("WHEA_UNCORRECTABLE_ERROR", "Fatal hardware error reported by the CPU (WHEA) — CPU, board, RAM or PSU."),
        0x12B => ("FAULTY_HARDWARE_CORRUPTED_PAGE", "Memory page corrupted by hardware — faulty RAM."),
        0x133 => ("DPC_WATCHDOG_VIOLATION", "A driver stayed too long at high IRQL — often the storage driver / SSD firmware."),
        0x139 => ("KERNEL_SECURITY_CHECK_FAILURE", "Kernel detected corrupted structures — faulty driver or RAM."),
        0x13A => ("KERNEL_MODE_HEAP_CORRUPTION", "Kernel heap corrupted — faulty driver."),
        0x144 => ("BUGCODE_USB3_DRIVER", "Error in the USB 3.x (xHCI) driver."),
        0x154 => ("UNEXPECTED_STORE_EXCEPTION", "Exception in the compressed memory store — often SSD or storage driver."),
        0x15E => ("BUGCODE_NDIS_DRIVER_LIVE_DUMP", "Problem reported by a network (NDIS) driver."),
        0x1C4 => ("DRIVER_VERIFIER_DETECTED_VIOLATION_LIVEDUMP", "Driver Verifier (live dump)."),
        0x1CA => ("SYNTHETIC_WATCHDOG_TIMEOUT", "Synthetic watchdog expired — the system froze (often in VMs)."),
        0x1E2 => ("INVALID_KERNEL_STACK_ADDRESS", "Invalid kernel stack address."),
        _ => return (format!("BUGCHECK_0x{code:X}"), "Unfamiliar bug check code — analyze the dump with WinDbg."),
    };
    (n.to_string(), d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(code: &str, kind: Option<&str>, drv: Option<&str>) -> &'static str {
        advise(code, kind, drv, false).area
    }

    #[test]
    fn area_by_stop_code_without_driver() {
        let cases = [
            ("VIDEO_TDR_FAILURE", "Graphics card / driver"),
            ("VIDEO_DXGKRNL_FATAL_ERROR", "Graphics card / driver"),
            ("WHEA_UNCORRECTABLE_ERROR", "Hardware (CPU / memory / power)"),
            ("CLOCK_WATCHDOG_TIMEOUT", "Hardware (CPU / memory / power)"),
            ("MEMORY_MANAGEMENT", "Memory (RAM)"),
            ("FAULTY_HARDWARE_CORRUPTED_PAGE", "Memory (RAM)"),
            ("PAGE_FAULT_IN_NONPAGED_AREA", "Memory (RAM)"),
            ("KERNEL_DATA_INPAGE_ERROR", "Disk / storage"),
            ("NTFS_FILE_SYSTEM", "Disk / storage"),
            ("DPC_WATCHDOG_VIOLATION", "Disk / storage"),
            ("DRIVER_POWER_STATE_FAILURE", "Sleep / power transition"),
            ("ACPI_BIOS_ERROR", "BIOS / firmware"),
            ("CRITICAL_PROCESS_DIED", "Windows system files"),
            ("BAD_SYSTEM_CONFIG_INFO", "Windows system files"),
            ("KERNEL_SECURITY_CHECK_FAILURE", "Driver or memory"),
            ("IRQL_NOT_LESS_OR_EQUAL", "Driver"),
            ("DRIVER_IRQL_NOT_LESS_OR_EQUAL", "Driver"),
            ("MANUALLY_INITIATED_CRASH", "Manual crash"),
            ("SOMETHING_NEVER_SEEN", "Unknown"),
        ];
        for (code, expected) in cases {
            assert_eq!(area(code, None, None), expected, "{code}");
        }
    }

    #[test]
    fn stop_code_with_hex_prefix_is_recognized() {
        assert_eq!(area("0x0000001A MEMORY_MANAGEMENT", None, None), "Memory (RAM)");
    }

    #[test]
    fn area_by_driver_name_on_generic_driver_code() {
        let cases = [
            ("nvlddmkm.sys", "Graphics card / driver"),
            ("Netwtw10.sys", "Network driver"),
            ("stornvme.sys", "Disk / storage"),
            ("ntfs.sys", "Disk / storage"),
            ("USBXHCI.SYS", "USB device / driver"),
            ("somevendor.sys", "Driver"),
        ];
        for (drv, expected) in cases {
            assert_eq!(area("IRQL_NOT_LESS_OR_EQUAL", None, Some(drv)), expected, "{drv}");
        }
    }

    #[test]
    fn kind_is_used_when_driver_name_is_missing() {
        assert_eq!(area("SYSTEM_SERVICE_EXCEPTION", Some("Network"), None), "Network driver");
        assert_eq!(area("SYSTEM_SERVICE_EXCEPTION", Some("Storage"), None), "Disk / storage");
        assert_eq!(area("SYSTEM_SERVICE_EXCEPTION", Some("Video"), None), "Graphics card / driver");
    }

    #[test]
    fn localized_category_text_is_not_a_kind() {
        assert_eq!(area("SYSTEM_SERVICE_EXCEPTION", Some("Rețea"), None), "Windows system files");
    }

    #[test]
    fn dpc_watchdog_with_named_non_storage_driver_is_driver() {
        assert_eq!(area("DPC_WATCHDOG_VIOLATION", None, Some("somevendor.sys")), "Driver");
    }

    #[test]
    fn generic_kernel_culprit_is_ignored() {
        assert_eq!(advise("MEMORY_MANAGEMENT", None, Some("ntoskrnl.exe"), true).area, "Memory (RAM)");
    }

    #[test]
    fn bugcheck_names() {
        assert_eq!(describe_bugcheck(0x1A).0, "MEMORY_MANAGEMENT");
        assert_eq!(describe_bugcheck(0x116).0, "VIDEO_TDR_FAILURE");
        assert_eq!(describe_bugcheck(0x9999).0, "BUGCHECK_0x9999");
    }
}
