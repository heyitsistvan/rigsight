// SPDX-License-Identifier: GPL-3.0-or-later
// Event explanations ported from SMD Win (Data/EventDB/events.json) © Paul Chirilă — unofficial Rust port.
//! Recent errors and warnings from the System and Application logs, each matched against a table of plain-language
//! explanations; plus unexpected-shutdown times and error/warning counts for the health and dashboard pages.

use super::evt;
use chrono::{DateTime, Local};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Normal activity or known noise.
    Routine,
    /// Worth a look when it repeats.
    Watch,
    /// Points to a real problem.
    Serious,
}

/// A known event: what it means and what to do.
#[derive(Debug)]
pub struct Known {
    pub provider: &'static str,
    pub aliases: &'static [&'static str],
    pub id: u32,
    pub severity: Severity,
    pub title: &'static str,
    pub meaning: &'static str,
    pub steps: &'static [&'static str],
    /// Slug of the page that helps (see `PageId::from_slug`).
    pub page: Option<&'static str>,
}

/// The explanation for an event, matched on provider name (or classic source name / alias) and event ID.
pub fn explain(provider: &str, source: Option<&str>, id: u32) -> Option<&'static Known> {
    let names: Vec<&str> = std::iter::once(provider).chain(source).filter(|s| !s.is_empty()).collect();
    KNOWN.iter().find(|k| {
        k.id == id && names.iter().any(|n| k.provider.eq_ignore_ascii_case(n) || k.aliases.iter().any(|a| a.eq_ignore_ascii_case(n)))
    })
}

/// One event shown in the list.
#[derive(Clone, Debug)]
pub struct EventItem {
    pub time: DateTime<Local>,
    /// 1 critical, 2 error, 3 warning, 4 information.
    pub level: u8,
    pub log: String,
    pub provider: String,
    pub id: u32,
    /// The message Windows shows (may be empty when the provider's message files are missing).
    pub message: String,
    /// EventData values, for events without a message.
    pub data: Vec<String>,
    pub known: Option<&'static Known>,
    /// Lower-case text used by the search box.
    pub hay: String,
}

impl EventItem {
    pub fn level_name(&self) -> &'static str {
        match self.level {
            1 => "Critical",
            2 => "Error",
            3 => "Warning",
            0 | 4 => "Information",
            _ => "Verbose",
        }
    }

    /// A one-line summary: the known title, else the first line of the message.
    pub fn summary(&self) -> String {
        if let Some(k) = self.known {
            return k.title.to_string();
        }
        let first = self.message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        if !first.is_empty() {
            return first.chars().take(160).collect();
        }
        let d: Vec<&str> = self.data.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).take(3).collect();
        if d.is_empty() { format!("{} event {}", self.provider, self.id) } else { d.join(" · ").chars().take(160).collect() }
    }
}

#[derive(Clone, Debug, Default)]
pub struct EventScan {
    pub items: Vec<EventItem>,
    /// Channels that could not be read, with the reason.
    pub errors: Vec<String>,
    /// True when a log had more matching events than were read.
    pub truncated: bool,
    pub days: u32,
}

/// XPath condition for levels 1..=max_level (1 critical, 2 +errors, 3 +warnings).
fn level_clause(max_level: u8) -> String {
    let parts: Vec<String> = (1..=max_level.clamp(1, 4)).map(|l| format!("Level={l}")).collect();
    format!("({})", parts.join(" or "))
}

fn item_from(raw: evt::RawEvent, log: &str) -> Option<EventItem> {
    let xml = &raw.xml;
    let time = evt::time_created(xml)?;
    let id = evt::event_id(xml)?;
    let level = evt::level(xml).unwrap_or(0);
    let (provider, source) = evt::provider(xml);
    let known = explain(&provider, source.as_deref(), id);
    let data: Vec<String> = evt::data_items(xml).into_iter().map(|(_, v)| v).filter(|v| !v.trim().is_empty()).collect();
    let message = raw.message.unwrap_or_default();
    let mut item = EventItem { time, level, log: log.to_string(), provider, id, message, data, known, hay: String::new() };
    item.hay = format!("{} {} {} {} {}", item.provider, item.id, item.summary(), item.message, known.map(|k| k.meaning).unwrap_or("")).to_lowercase();
    Some(item)
}

/// Errors (and warnings when `max_level` is 3) from the given logs, newest first.
/// `progress(fraction, text)` reports progress; `stop()` cancels.
pub fn recent(logs: &[&str], days: u32, max_level: u8, max_per_log: usize, progress: &dyn Fn(f32, String), stop: &dyn Fn() -> bool) -> EventScan {
    let xpath = format!("*[System[{} and {}]]", level_clause(max_level), evt::within_days(days));
    let mut scan = EventScan { days, ..Default::default() };
    for (i, log) in logs.iter().enumerate() {
        progress(i as f32 / logs.len().max(1) as f32, format!("Reading the {log} log…"));
        match evt::query(log, &xpath, max_per_log + 1, true, stop) {
            Ok(raws) => {
                if raws.len() > max_per_log {
                    scan.truncated = true;
                }
                scan.items.extend(raws.into_iter().take(max_per_log).filter_map(|r| item_from(r, log)));
            }
            Err(e) => scan.errors.push(e),
        }
        if stop() {
            break;
        }
    }
    scan.items.sort_by(|a, b| b.time.cmp(&a.time));
    scan
}

/// Times of unexpected shutdowns (Kernel-Power 41 and EventLog 6008) in the last `days`, newest first.
/// Both events are usually written for the same incident; entries within 10 minutes count once.
pub fn unexpected_shutdowns(days: u32) -> Result<Vec<DateTime<Local>>, String> {
    let xpath = format!(
        "*[System[((Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41) or (Provider[@Name='EventLog'] and EventID=6008)) and {}]]",
        evt::within_days(days)
    );
    let raws = evt::query("System", &xpath, 2000, false, &|| false)?;
    let mut times: Vec<DateTime<Local>> = raws.iter().filter_map(|r| evt::time_created(&r.xml)).collect();
    times.sort_by(|a, b| b.cmp(a));
    let mut out: Vec<DateTime<Local>> = Vec::new();
    for t in times {
        if out.last().is_none_or(|l| (*l - t).num_minutes().abs() > 10) {
            out.push(t);
        }
    }
    Ok(out)
}

/// (errors incl. critical, warnings) in the System and Application logs over the last `days`.
/// Fails only when neither log can be read.
pub fn recent_counts(days: u32) -> Result<(usize, usize), String> {
    let within = evt::within_days(days);
    let err_q = format!("*[System[(Level=1 or Level=2) and {within}]]");
    let warn_q = format!("*[System[Level=3 and {within}]]");
    let (mut errors, mut warnings, mut ok, mut last_err) = (0usize, 0usize, false, String::new());
    for log in ["System", "Application"] {
        match (evt::count(log, &err_q, 100_000), evt::count(log, &warn_q, 100_000)) {
            (Ok(e), Ok(w)) => {
                errors += e;
                warnings += w;
                ok = true;
            }
            (Err(e), _) | (_, Err(e)) => last_err = e,
        }
    }
    if ok { Ok((errors, warnings)) } else { Err(last_err) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_by_provider_alias_or_source() {
        let k = explain("Microsoft-Windows-Kernel-Power", None, 41).expect("kernel-power 41");
        assert_eq!(k.severity, Severity::Serious);
        assert_eq!(k.page, Some("crashes"));
        assert!(explain("Service Control Manager", None, 7000).is_some());
        // classic source name given as EventSourceName
        assert!(explain("Some-Provider", Some("BugCheck"), 1001).is_some());
        assert!(explain("disk", None, 7).is_some());
        assert!(explain("Microsoft-Windows-Kernel-Power", None, 999_999).is_none());
    }

    #[test]
    fn table_is_sane() {
        assert!(KNOWN.len() >= 60);
        for k in KNOWN {
            assert!(!k.title.is_empty() && !k.meaning.is_empty(), "{} {}", k.provider, k.id);
            if let Some(p) = k.page {
                assert!(crate::pages::PageId::from_slug(p).is_some(), "bad page slug {p}");
            }
        }
    }

    #[test]
    fn level_clause_lists_levels() {
        assert_eq!(level_clause(3), "(Level=1 or Level=2 or Level=3)");
        assert_eq!(level_clause(1), "(Level=1)");
    }
}

/// Plain-language explanations, ported from the original's Data/EventDB/events.json (System and Application logs).
#[rustfmt::skip]
pub static KNOWN: &[Known] = &[
    Known { provider: ".NET Runtime", aliases: &[], id: 1026, severity: Severity::Watch, title: ".NET program crashed", meaning: "A program built with .NET closed because of an error it didn't handle. The details show the program and the error type.", steps: &["Update or reinstall the program.", "Repair/install the required .NET version."], page: Some("apps") },
    Known { provider: "ACPI", aliases: &["Microsoft-Windows-ACPI"], id: 13, severity: Severity::Watch, title: "Embedded controller timeout", meaning: "The laptop's embedded controller (the small chip handling battery, keyboard, fans and lid) didn't answer in time. Can cause battery or fan misreadings; usually a BIOS/firmware bug.", steps: &["Update the BIOS/EC firmware from the laptop maker."], page: Some("power") },
    Known { provider: "ACPI", aliases: &["Microsoft-Windows-ACPI"], id: 15, severity: Severity::Watch, title: "Embedded controller unexpected data", meaning: "The laptop's embedded controller sent data nobody asked for, usually because the BIOS talks to it without coordinating with Windows. Normally a firmware bug.", steps: &["Update the BIOS/EC firmware from the laptop maker."], page: Some("power") },
    Known { provider: "Application Error", aliases: &["Microsoft-Windows-Application Error"], id: 1000, severity: Severity::Watch, title: "Program crashed", meaning: "A program closed unexpectedly. The details name the program and the module (DLL) where the crash happened.", steps: &["Update or reinstall the program.", "If the module is a driver/overlay DLL, update or remove it.", "Frequent crashes in many apps: test RAM."], page: Some("apps") },
    Known { provider: "Application Hang", aliases: &["Microsoft-Windows-Application Hang"], id: 1002, severity: Severity::Watch, title: "Program stopped responding", meaning: "A program froze and was closed (or the user closed it).", steps: &["Update the program.", "Check for slow disk or low memory if many apps hang."], page: Some("apps") },
    Known { provider: "Application Popup", aliases: &["Microsoft-Windows-Application Popup"], id: 26, severity: Severity::Watch, title: "System popup message", meaning: "Windows showed a pop-up message. Its meaning depends on the text (for example 'Delayed Write Failed' or a missing file).", steps: &["Read the popup text in the details."], page: None },
    Known { provider: "BTHUSB", aliases: &["Microsoft-Windows-BTHUSB"], id: 17, severity: Severity::Watch, title: "Bluetooth adapter failed", meaning: "The Bluetooth adapter failed and Windows stopped using it. Often after sleep; Bluetooth devices stop working.", steps: &["Restart the PC (full shutdown).", "Update or reinstall the Bluetooth driver.", "Disable power saving for the Bluetooth adapter."], page: Some("drivers") },
    Known { provider: "BTHUSB", aliases: &["Microsoft-Windows-BTHUSB"], id: 34, severity: Severity::Routine, title: "Bluetooth connection refused", meaning: "A connection attempt to a paired Bluetooth device failed or was rejected, often because the device is off or out of range. Harmless unless the device won't connect.", steps: &[], page: None },
    Known { provider: "disk", aliases: &["Disk"], id: 7, severity: Severity::Serious, title: "Disk has a bad block", meaning: "The drive reported a bad block (a damaged area that can't be read reliably). Data on it may be lost and the drive may be failing.", steps: &["Back up important data now.", "Check SMART status and run a surface scan on the Disk page.", "Plan to replace the drive if bad blocks grow."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 11, severity: Severity::Serious, title: "Disk controller error", meaning: "Windows got an error talking to the drive. Common causes: a failing drive, a loose or bad SATA/USB cable, a bad port, or a power problem.", steps: &["Reseat or replace the data/power cable; try another port.", "Check SMART on the Disk page.", "Update the storage/chipset driver."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 15, severity: Severity::Watch, title: "Disk not ready", meaning: "A drive was not ready when Windows tried to use it. Often a USB drive or card reader that is slow to wake or was just connected.", steps: &["If it's an internal drive, check cables and power.", "Check SMART on the Disk page."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 51, severity: Severity::Watch, title: "Error during paging to disk", meaning: "An error happened while moving memory data to or from the disk. One entry after unplugging a USB drive is harmless; repeated entries on an internal drive can mean a failing drive or cable.", steps: &["Check which disk is named (Harddisk0 is usually the system disk).", "Check SMART and cables on the Disk page."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 52, severity: Severity::Serious, title: "Disk predicts it will fail", meaning: "The drive's own health monitoring (SMART) says it is likely to fail soon.", steps: &["Back up all data immediately.", "Replace the drive.", "Confirm SMART values on the Disk page."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 153, severity: Severity::Watch, title: "Disk operation retried", meaning: "A read/write request to the disk took too long or failed and Windows retried it. Occasional entries are tolerable; many point to a slow, failing drive, cable or controller issue.", steps: &["Check SMART and response times on the Disk page.", "Check cables; update storage driver and SSD firmware."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 154, severity: Severity::Serious, title: "Disk hardware error", meaning: "A read/write request failed because the drive reported a hardware error. The drive is likely damaged.", steps: &["Back up data now.", "Run SMART check and surface scan on the Disk page.", "Replace the drive if errors continue."], page: Some("storage") },
    Known { provider: "disk", aliases: &["Disk"], id: 157, severity: Severity::Watch, title: "Disk was removed suddenly", meaning: "A drive disappeared without being safely removed. Normal if a USB drive was unplugged; on an internal drive it points to a power, cable or drive failure.", steps: &["If internal: check cables, power supply and SMART.", "For USB: use 'Safely Remove Hardware' before unplugging."], page: Some("storage") },
    Known { provider: "Display", aliases: &["Microsoft-Windows-Display"], id: 4101, severity: Severity::Watch, title: "Graphics driver recovered", meaning: "The graphics driver stopped responding and Windows restarted it (screen may have gone black briefly). Occasional is tolerable; frequent means driver, overheating, overclock or GPU/PSU problems.", steps: &["Clean-install the latest (or previous stable) graphics driver.", "Check GPU temperature; remove GPU overclock.", "Run a GPU stress test."], page: Some("stress") },
    Known { provider: "e1dexpress", aliases: &["e1iexpress", "e1rexpress", "e1cexpress"], id: 27, severity: Severity::Watch, title: "Network cable disconnected", meaning: "The Intel wired network adapter lost its link (cable unplugged, router off, or link dropped). Frequent drops point to a bad cable, port or power saving.", steps: &["Replace the network cable; try another router port.", "Disable 'Energy Efficient Ethernet' in adapter settings.", "Update the Intel network driver."], page: Some("network") },
    Known { provider: "ESENT", aliases: &[], id: 455, severity: Severity::Routine, title: "Database log file error", meaning: "A program's small internal database (often the browser/Web cache WebCacheV01 or Search) couldn't open a log file. Usually harmless; Windows recreates it.", steps: &[], page: None },
    Known { provider: "ESENT", aliases: &[], id: 916, severity: Severity::Routine, title: "Database feature notice", meaning: "Informational message about an internal database feature being enabled. Harmless.", steps: &[], page: None },
    Known { provider: "EventLog", aliases: &["Microsoft-Windows-EventLog"], id: 6008, severity: Severity::Watch, title: "Previous shutdown was unexpected", meaning: "The last shutdown was not clean: power loss, freeze, forced power-off or a crash. Usually appears together with Kernel-Power 41.", steps: &["Look for Kernel-Power 41 and BugCheck 1001 at the same time.", "Check the Crash page for a blue screen."], page: Some("crashes") },
    Known { provider: "iaStorA", aliases: &["iaStorAC", "iaStorAVC", "iaStorV"], id: 129, severity: Severity::Watch, title: "Storage device was reset", meaning: "The Intel RST storage driver reset a drive because a request didn't finish in time. Repeated resets cause freezes and point to a failing drive, bad cable, power-saving issues or outdated firmware/driver.", steps: &["Check SMART on the Disk page.", "Update SSD firmware and the storage/chipset driver.", "For SATA, replace the cable; try disabling link power saving."], page: Some("storage") },
    Known { provider: "LsaSrv", aliases: &["Microsoft-Windows-LSA"], id: 40960, severity: Severity::Watch, title: "Authentication error", meaning: "The security system got an authentication error talking to a server (often a domain controller or network share).", steps: &["Check network, time sync and saved credentials."], page: Some("network") },
    Known { provider: "Microsoft-Windows-CAPI2", aliases: &["CAPI2"], id: 4107, severity: Severity::Routine, title: "Root certificate list update failed", meaning: "Windows couldn't extract an updated list of trusted root certificates, usually a temporary download or clock issue. Harmless if websites open normally.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-Dhcp-Client", aliases: &["Dhcp-Client"], id: 1001, severity: Severity::Watch, title: "No IP address from DHCP", meaning: "The network adapter didn't get an address from the router/DHCP server. Common at startup or after waking; repeated means no connection.", steps: &["Check the cable/Wi-Fi connection and restart the router.", "Run 'ipconfig /renew'."], page: Some("network") },
    Known { provider: "Microsoft-Windows-Dhcp-Client", aliases: &["Dhcp-Client"], id: 1002, severity: Severity::Watch, title: "IP lease denied", meaning: "The router/DHCP server refused the address this PC asked for (DHCPNACK). Usually harmless when moving between networks; Windows then asks for a new address.", steps: &["If no connection follows, restart the router and run 'ipconfig /renew'."], page: Some("network") },
    Known { provider: "Microsoft-Windows-DistributedCOM", aliases: &["DistributedCOM", "DCOM"], id: 10005, severity: Severity::Routine, title: "DCOM couldn't start a service", meaning: "A component asked for a service that is disabled or can't start. Error 1058 means the service is disabled, often on purpose. Usually harmless.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-DistributedCOM", aliases: &["DistributedCOM", "DCOM"], id: 10010, severity: Severity::Routine, title: "Component didn't register in time", meaning: "A background component was started but didn't check in within the time limit. Very common and usually harmless unless a specific app fails at the same time.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-DistributedCOM", aliases: &["DistributedCOM", "DCOM"], id: 10016, severity: Severity::Routine, title: "DCOM permission notice", meaning: "A Windows component tried to use another component without the needed permission. Microsoft states this is expected and can be ignored; it doesn't affect how Windows works.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-DistributedCOM", aliases: &["DistributedCOM", "DCOM"], id: 10028, severity: Severity::Watch, title: "DCOM couldn't reach a computer", meaning: "Windows couldn't talk to another computer over the network via DCOM, often a printer, server or PC that no longer exists or is offline.", steps: &["Remove old printers/servers that point to the named computer.", "Check network/firewall if the computer should be reachable."], page: Some("network") },
    Known { provider: "Microsoft-Windows-DNS-Client", aliases: &["DNS Client Events", "DNS-Client"], id: 1014, severity: Severity::Routine, title: "Name lookup timed out", meaning: "A DNS name lookup (turning a name into an address) got no answer. For the name 'wpad' this is normal noise. Many lookups failing for real sites means a DNS or internet problem.", steps: &[], page: Some("network") },
    Known { provider: "Microsoft-Windows-DriverFrameworks-UserMode", aliases: &["DriverFrameworks-UserMode"], id: 10110, severity: Severity::Watch, title: "User-mode driver crashed", meaning: "A driver running outside the kernel (for USB devices, sensors, phones, printers, etc.) had a problem and its host process was stopped.", steps: &["Find the device in the details; reconnect it.", "Update or reinstall its driver."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-DriverFrameworks-UserMode", aliases: &["DriverFrameworks-UserMode"], id: 10111, severity: Severity::Watch, title: "Device went offline", meaning: "A device using a user-mode driver went offline and was disabled after errors, often a USB device disconnecting.", steps: &["Reconnect the device; try another USB port or cable.", "Update its driver."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-Eventlog", aliases: &["Eventlog"], id: 104, severity: Severity::Watch, title: "Event log was cleared", meaning: "Someone or some program cleared an event log. Normal after cleanup tools; unexpected clearing can hide problems or intrusion.", steps: &["Check which user did it (details) and whether it was intended."], page: None },
    Known { provider: "Microsoft-Windows-GroupPolicy", aliases: &["GroupPolicy"], id: 1054, severity: Severity::Watch, title: "Can't find domain controller", meaning: "Group Policy couldn't get the name of a domain controller, usually a network or DNS problem on a domain PC.", steps: &["Check the network and that DNS points to the domain's DNS servers."], page: Some("network") },
    Known { provider: "Microsoft-Windows-GroupPolicy", aliases: &["GroupPolicy"], id: 1055, severity: Severity::Watch, title: "Can't resolve computer name", meaning: "Group Policy couldn't resolve the computer name, usually a DNS or domain membership problem.", steps: &["Check DNS settings; run 'gpupdate /force'."], page: Some("network") },
    Known { provider: "Microsoft-Windows-GroupPolicy", aliases: &["GroupPolicy"], id: 1058, severity: Severity::Watch, title: "Can't read policy files", meaning: "Group Policy couldn't read policy files from the domain controller (gpt.ini). Network, DNS or permission problem.", steps: &["Check network access to the domain; run 'gpupdate /force'."], page: Some("network") },
    Known { provider: "Microsoft-Windows-GroupPolicy", aliases: &["GroupPolicy"], id: 1085, severity: Severity::Watch, title: "Policy settings not applied", meaning: "Windows failed to apply one group of policy settings (named in the message).", steps: &["Run 'gpresult /h report.html' to see the error."], page: None },
    Known { provider: "Microsoft-Windows-GroupPolicy", aliases: &["GroupPolicy"], id: 1129, severity: Severity::Watch, title: "No network for Group Policy", meaning: "Group Policy failed because there was no network connection to a domain controller. Common at startup on Wi-Fi or VPN; a problem if it repeats.", steps: &["Check network connection; run 'gpupdate /force' once connected."], page: Some("network") },
    Known { provider: "Microsoft-Windows-GroupPolicy", aliases: &["GroupPolicy"], id: 1130, severity: Severity::Watch, title: "Policy script failed", meaning: "A startup, shutdown, logon or logoff script from Group Policy failed to run.", steps: &["Check the script path and permissions in the details."], page: None },
    Known { provider: "Microsoft-Windows-Hyper-V-Hypervisor", aliases: &["Hyper-V-Hypervisor"], id: 41, severity: Severity::Watch, title: "Hypervisor didn't start", meaning: "Hyper-V (virtualization) couldn't start because hardware virtualization (Intel VT-x / AMD-V) is off in the BIOS or not available.", steps: &["Enable virtualization (VT-x/AMD-V/SVM) in the BIOS if Hyper-V, WSL or VBS is needed."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-Kernel-PnP", aliases: &["Kernel-PnP"], id: 219, severity: Severity::Watch, title: "Driver failed to load for device", meaning: "A driver didn't load for a device during startup. Very often harmless (e.g. WudfRd for a device that loads later); investigate if a device isn't working.", steps: &["Check Device Manager / Drivers page for devices with errors.", "Reinstall or update the driver for the named device."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-Kernel-PnP", aliases: &["Kernel-PnP"], id: 225, severity: Severity::Routine, title: "App blocked device removal", meaning: "A program was using a device (usually a USB drive) and stopped it from being ejected. The details name the program.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-Kernel-Power", aliases: &["Kernel-Power"], id: 41, severity: Severity::Serious, title: "Unexpected restart", meaning: "The PC restarted without shutting down properly first: power was lost, the system froze and was reset, or it crashed. If BugcheckCode in the details is not 0, there was a blue screen; if it is 0, power was cut or the PC was hard-reset.", steps: &["Check the Crash page for a blue screen at the same time.", "If BugcheckCode is 0: check PSU, power cable, overheating, or a held power button.", "Run a stress test to see if the PC shuts off under load."], page: Some("crashes") },
    Known { provider: "Microsoft-Windows-Kernel-Power", aliases: &["Kernel-Power"], id: 86, severity: Severity::Serious, title: "Shutdown: critical temperature", meaning: "Windows turned the PC off because a temperature sensor (thermal zone) reported a critical level. This protects the hardware from heat damage.", steps: &["Check CPU/GPU temperatures under load.", "Clean dust from fans and heatsinks; check that all fans spin.", "Renew thermal paste if temperatures stay high."], page: Some("stress") },
    Known { provider: "Microsoft-Windows-Kernel-Power", aliases: &["Kernel-Power"], id: 137, severity: Severity::Routine, title: "Firmware changed CPU settings on resume", meaning: "The BIOS/UEFI changed some processor memory settings (MTRRs) while the PC was hibernating. Harmless if the PC wakes up and runs normally.", steps: &[], page: Some("power") },
    Known { provider: "Microsoft-Windows-Kernel-Processor-Power", aliases: &["Kernel-Processor-Power"], id: 37, severity: Severity::Watch, title: "CPU speed limited by firmware", meaning: "The BIOS/firmware is holding a processor below its normal speed, usually because of heat, a weak power supply/charger, or a power-saving setting. Occasional entries are common on laptops.", steps: &["Check CPU temperature and throttling on the Stress page.", "On laptops, test with the original charger plugged in.", "Update the BIOS if it repeats while cool."], page: Some("stress") },
    Known { provider: "Microsoft-Windows-MemoryDiagnostics-Results", aliases: &["MemoryDiagnostics-Results"], id: 1102, severity: Severity::Serious, title: "Memory test found errors", meaning: "Windows Memory Diagnostic detected hardware errors in RAM.", steps: &["Test modules one at a time to find the bad stick.", "Replace the faulty module."], page: Some("ram") },
    Known { provider: "Microsoft-Windows-MemoryDiagnostics-Results", aliases: &["MemoryDiagnostics-Results"], id: 1202, severity: Severity::Serious, title: "Memory test found errors", meaning: "Windows Memory Diagnostic detected hardware errors in RAM (logged after the next sign-in).", steps: &["Test modules one at a time to find the bad stick.", "Replace the faulty module."], page: Some("ram") },
    Known { provider: "Microsoft-Windows-Ntfs", aliases: &["Ntfs"], id: 50, severity: Severity::Serious, title: "Delayed write failed", meaning: "Windows couldn't finish saving data to a drive, so some data may be lost. Typical with a USB drive unplugged too early, or a failing drive/cable.", steps: &["Run chkdsk on the drive named in the message.", "Check SMART and cables on the Disk page."], page: Some("storage") },
    Known { provider: "Microsoft-Windows-Ntfs", aliases: &["Ntfs"], id: 55, severity: Severity::Serious, title: "File system is corrupted", meaning: "The file system structure on a drive is damaged and can't be used safely. Caused by power loss, forced shutdowns, or a failing disk.", steps: &["Run 'chkdsk X: /f' on the named drive (restart may be needed).", "Check SMART on the Disk page.", "Back up important data."], page: Some("storage") },
    Known { provider: "Microsoft-Windows-Ntfs", aliases: &["Ntfs"], id: 98, severity: Severity::Watch, title: "Volume health check", meaning: "Windows checked a drive's file system. If the message says the volume is healthy, nothing is needed. If it says it needs an offline scan/repair (chkdsk), the file system has errors.", steps: &["If repair is needed: run 'chkdsk X: /f' and restart.", "Check SMART if it keeps coming back."], page: Some("storage") },
    Known { provider: "Microsoft-Windows-Ntfs", aliases: &["Ntfs"], id: 137, severity: Severity::Watch, title: "Transaction manager error", meaning: "The part of NTFS that tracks transactions on a volume hit an error it can't retry. Often related to file system damage or removable drives.", steps: &["Run 'chkdsk X: /f' on the named volume.", "Run 'sfc /scannow' if it's the system drive."], page: Some("storage") },
    Known { provider: "Microsoft-Windows-Ntfs", aliases: &["Ntfs"], id: 140, severity: Severity::Watch, title: "Failed to flush transaction log", meaning: "Windows couldn't write file system bookkeeping to a volume; data corruption may follow. Very common with USB drives removed early or disks going to sleep.", steps: &["Identify the volume (HarddiskVolumeN) in the details.", "Run chkdsk on it; check SMART on the Disk page."], page: Some("storage") },
    Known { provider: "Microsoft-Windows-Resource-Exhaustion-Detector", aliases: &["Resource-Exhaustion-Detector"], id: 2004, severity: Severity::Serious, title: "Low memory detected", meaning: "Windows diagnosed a low virtual memory condition. The details list the programs using the most memory.", steps: &["Close or fix the program using the most memory.", "Make sure the page file is enabled.", "Consider adding RAM."], page: Some("ram") },
    Known { provider: "Microsoft-Windows-Search", aliases: &["Search"], id: 3036, severity: Severity::Routine, title: "Search can't reach location", meaning: "Windows Search couldn't access one of its indexed locations (often Offline Files or a disconnected drive). Harmless.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-Security-Kerberos", aliases: &["Security-Kerberos", "Kerberos"], id: 4, severity: Severity::Watch, title: "Kerberos: wrong server identity", meaning: "A domain sign-in ticket was rejected by a server (KRB_AP_ERR_MODIFIED). Usually duplicate or stale DNS records or computer names on a domain network.", steps: &["Check DNS records for the named server.", "Rejoin the computer to the domain if its account is broken."], page: Some("network") },
    Known { provider: "Microsoft-Windows-Security-SPP", aliases: &["Security-SPP"], id: 1014, severity: Severity::Routine, title: "License acquisition failed", meaning: "Windows couldn't obtain a license from Microsoft's servers, usually because the network wasn't ready. Harmless if Windows shows as activated.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-Security-SPP", aliases: &["Security-SPP"], id: 8198, severity: Severity::Watch, title: "Activation failed", meaning: "Windows activation failed. The hr= code shows why (no internet, invalid key, or activation server unreachable).", steps: &["Check activation status in Settings > System > Activation."], page: None },
    Known { provider: "Microsoft-Windows-Time-Service", aliases: &["Time-Service", "W32Time"], id: 36, severity: Severity::Watch, title: "Clock not synced for a long time", meaning: "The clock hasn't been synchronized for a long time (often 24 hours) because no time source answered. The clock may drift.", steps: &["Check internet access.", "Run 'w32tm /resync' as administrator."], page: Some("network") },
    Known { provider: "Microsoft-Windows-Time-Service", aliases: &["Time-Service", "W32Time"], id: 47, severity: Severity::Watch, title: "No reply from time server", meaning: "The configured time server didn't answer after several tries. Harmless when offline; repeated with internet may mean a firewall blocks time (UDP port 123).", steps: &["Check that the clock is correct.", "Try another time server in Date & Time settings."], page: Some("network") },
    Known { provider: "Microsoft-Windows-Time-Service", aliases: &["Time-Service", "W32Time"], id: 129, severity: Severity::Routine, title: "No domain time source found", meaning: "The PC tried to find a domain controller for time and couldn't. Normal on home PCs not in a domain, and at startup before the network is up.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-Time-Service", aliases: &["Time-Service", "W32Time"], id: 134, severity: Severity::Routine, title: "Time server name not resolved", meaning: "The time server name (e.g. time.windows.com) couldn't be looked up, usually because the network wasn't ready yet. Harmless if the clock is correct.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-Time-Service", aliases: &["Time-Service", "W32Time"], id: 158, severity: Severity::Routine, title: "VM time provider not used", meaning: "The virtual-machine time provider says it isn't needed because this isn't a virtual machine. Normal on physical PCs.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-TPM-WMI", aliases: &["TPM-WMI"], id: 1795, severity: Severity::Watch, title: "Firmware rejected Secure Boot update", meaning: "The BIOS/UEFI returned an error while Windows tried to update Secure Boot certificates.", steps: &["Update the BIOS/UEFI from the PC maker."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-TPM-WMI", aliases: &["TPM-WMI"], id: 1796, severity: Severity::Watch, title: "Secure Boot update error", meaning: "An unexpected error happened while updating Secure Boot data; Windows retries at the next restart. Also logged when Secure Boot is disabled.", steps: &["Restart and check if the event returns.", "Update the BIOS; check Secure Boot is enabled."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-TPM-WMI", aliases: &["TPM-WMI"], id: 1801, severity: Severity::Watch, title: "Secure Boot certs not yet applied", meaning: "New Secure Boot certificates are ready but haven't been written to the firmware yet. Part of Microsoft's certificate rollout (old 2011 certificates expire in 2026).", steps: &["Install Windows updates and a current BIOS; restart."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-User Profiles Service", aliases: &["User Profile Service", "Userenv"], id: 1511, severity: Severity::Serious, title: "Signed in with temporary profile", meaning: "Windows couldn't load the user's profile and signed in with a temporary one. Files and settings seem missing and changes will be lost at sign-out.", steps: &["Don't save work in the temporary profile.", "Fix the profile's registry entry (ProfileList) or restore from backup.", "Check disk health."], page: Some("storage") },
    Known { provider: "Microsoft-Windows-User Profiles Service", aliases: &["User Profile Service", "Userenv"], id: 1530, severity: Severity::Routine, title: "Profile file still in use", meaning: "At sign-out, some program still held the user's registry file; Windows unloaded it anyway. Normal and harmless.", steps: &[], page: None },
    Known { provider: "Microsoft-Windows-WER-SystemErrorReporting", aliases: &["BugCheck"], id: 1001, severity: Severity::Serious, title: "Blue screen (crash) occurred", meaning: "The PC restarted after a blue screen (bugcheck). The message shows the stop code and where a crash dump was saved.", steps: &["Open the Crash page to see the stop code and the likely driver.", "Update or roll back the driver named in the dump.", "Test RAM and disk if crashes have different codes."], page: Some("crashes") },
    Known { provider: "Microsoft-Windows-WHEA-Logger", aliases: &["WHEA-Logger"], id: 1, severity: Severity::Serious, title: "Fatal hardware error recorded", meaning: "After a restart, Windows logged a fatal hardware error saved from the previous crash. The details name the component (processor, memory, PCI Express).", steps: &["Note the component and error source in the details.", "Remove overclocks/undervolts and load BIOS defaults.", "Test RAM and run a CPU stress test."], page: Some("crashes") },
    Known { provider: "Microsoft-Windows-WHEA-Logger", aliases: &["WHEA-Logger"], id: 17, severity: Severity::Watch, title: "Corrected PCI Express error", meaning: "A PCI Express link (to GPU, NVMe SSD, network card, etc.) had an error that was fixed automatically. Often harmless noise caused by power saving (ASPM); many per minute can slow the system.", steps: &["Note the device ID in the details to find which card it is.", "Update BIOS and chipset drivers.", "Reseat the card or try another slot."], page: Some("drivers") },
    Known { provider: "Microsoft-Windows-WHEA-Logger", aliases: &["WHEA-Logger"], id: 18, severity: Severity::Serious, title: "Fatal CPU/hardware error", meaning: "The processor reported an uncorrectable hardware error (machine check), which crashes the system. Common causes: unstable overclock/undervolt, overheating, bad CPU, RAM or motherboard.", steps: &["Load BIOS defaults and remove any overclock or undervolt.", "Check temperatures and run a stress test.", "Update the BIOS; test RAM."], page: Some("stress") },
    Known { provider: "Microsoft-Windows-WHEA-Logger", aliases: &["WHEA-Logger"], id: 19, severity: Severity::Watch, title: "Corrected CPU error", meaning: "The processor detected and fixed an internal error (cache or bus). A few are harmless; frequent ones suggest an unstable overclock/undervolt, heat, or hardware starting to fail.", steps: &["Remove overclock/undervolt and load BIOS defaults.", "Update the BIOS; run a CPU stress test."], page: Some("stress") },
    Known { provider: "Microsoft-Windows-WHEA-Logger", aliases: &["WHEA-Logger"], id: 46, severity: Severity::Serious, title: "Memory hardware error", meaning: "A memory error was reported through the processor's error reporting (machine check). Usually faulty or unstable RAM, or wrong RAM timings/XMP/EXPO settings.", steps: &["Disable XMP/EXPO and test with default RAM speed.", "Run a RAM test; test one module at a time."], page: Some("ram") },
    Known { provider: "Microsoft-Windows-WHEA-Logger", aliases: &["WHEA-Logger"], id: 47, severity: Severity::Watch, title: "Corrected memory error", meaning: "A memory error was detected and fixed. Occasional ones may be tolerated; repeated ones point to failing or unstable RAM (often too-aggressive XMP/EXPO settings).", steps: &["Run a RAM test.", "Try default RAM settings (disable XMP/EXPO)."], page: Some("ram") },
    Known { provider: "Microsoft-Windows-WindowsUpdateClient", aliases: &["WindowsUpdateClient"], id: 20, severity: Severity::Watch, title: "Update failed to install", meaning: "An update failed to install. The error code (0x8...) tells why. Windows usually retries later.", steps: &["Note the KB number and error code.", "Run Windows Update troubleshooter; free disk space.", "Run 'DISM /Online /Cleanup-Image /RestoreHealth' then 'sfc /scannow'."], page: None },
    Known { provider: "Microsoft-Windows-WindowsUpdateClient", aliases: &["WindowsUpdateClient"], id: 25, severity: Severity::Watch, title: "Update check failed", meaning: "Windows Update couldn't check for updates. Usually network or proxy problems.", steps: &["Check internet/proxy settings; retry later."], page: Some("network") },
    Known { provider: "Microsoft-Windows-WindowsUpdateClient", aliases: &["WindowsUpdateClient"], id: 31, severity: Severity::Watch, title: "Update download failed", meaning: "Windows Update failed to download an update. Often network issues, a proxy, or a damaged update cache.", steps: &["Check internet connection and free space.", "Reset the update cache (SoftwareDistribution folder)."], page: Some("network") },
    Known { provider: "Microsoft-Windows-Winlogon", aliases: &["Winlogon"], id: 6005, severity: Severity::Watch, title: "Sign-in step is slow", meaning: "A sign-in component (often Group Policy) is taking a long time. Repeated entries explain slow sign-ins.", steps: &["See event 6006 for how long it took.", "Check network and startup programs."], page: Some("startup") },
    Known { provider: "Microsoft-Windows-Winlogon", aliases: &["Winlogon"], id: 6006, severity: Severity::Watch, title: "Sign-in step took long", meaning: "A sign-in component (often Group Policy) took a long time to finish. The details show how many seconds.", steps: &["Check network/domain connectivity if it's GPClient."], page: Some("startup") },
    Known { provider: "Microsoft-Windows-WMI", aliases: &["WMI"], id: 10, severity: Severity::Routine, title: "WMI event filter not reactivated", meaning: "A WMI event filter (a query left by software such as old OEM tools) couldn't be reactivated. Usually harmless.", steps: &[], page: None },
    Known { provider: "MsiInstaller", aliases: &[], id: 11708, severity: Severity::Watch, title: "Installation failed", meaning: "A Windows Installer setup failed. Look at events just before it (often 11xxx with an error number) for the reason.", steps: &["Run the installer again as administrator.", "Check free disk space; remove old versions first."], page: Some("apps") },
    Known { provider: "NETLOGON", aliases: &["Microsoft-Windows-NETLOGON"], id: 3095, severity: Severity::Routine, title: "Netlogon not needed", meaning: "This PC is in a workgroup, not a domain, so the Netlogon service isn't needed. Harmless.", steps: &[], page: None },
    Known { provider: "NETLOGON", aliases: &["Microsoft-Windows-NETLOGON"], id: 5719, severity: Severity::Routine, title: "No domain controller at startup", meaning: "The PC couldn't set up a secure session with a domain controller. Common at boot before the network is ready. If it repeats later on a domain PC, sign-in and policies may fail.", steps: &[], page: None },
    Known { provider: "nvlddmkm", aliases: &[], id: 13, severity: Severity::Watch, title: "NVIDIA graphics exception", meaning: "The NVIDIA driver reported a GPU error ('Graphics Exception', also called an Xid error). Often from an unstable overclock, bad driver, overheating or a failing GPU.", steps: &["Clean-install the NVIDIA driver.", "Remove GPU overclock; check temps under load."], page: Some("stress") },
    Known { provider: "nvlddmkm", aliases: &[], id: 14, severity: Severity::Watch, title: "NVIDIA GPU error", meaning: "The NVIDIA driver logged a GPU error with codes for NVIDIA's own diagnostics. Repeated entries point to driver, power or GPU hardware problems.", steps: &["Clean-install the NVIDIA driver.", "Check GPU power cables and PSU; run a GPU stress test."], page: Some("stress") },
    Known { provider: "nvlddmkm", aliases: &[], id: 153, severity: Severity::Watch, title: "NVIDIA GPU error occurred", meaning: "The NVIDIA driver reported an error on the GPU ('Error occurred on GPUID'), often together with a driver reset (Display 4101) or a crash.", steps: &["Clean-install the NVIDIA driver.", "Remove overclock; check temps and power cables."], page: Some("stress") },
    Known { provider: "partmgr", aliases: &["Microsoft-Windows-Partition"], id: 58, severity: Severity::Watch, title: "Duplicate disk signature", meaning: "Two disks have the same identity (signature), usually after cloning a drive. Windows takes one of them offline.", steps: &["Bring the disk online in Disk Management (this gives it a new signature)."], page: Some("storage") },
    Known { provider: "Perflib", aliases: &["Microsoft-Windows-Perflib"], id: 1008, severity: Severity::Routine, title: "Performance counter didn't open", meaning: "A performance counter provider (e.g. for BITS or a service) failed to open. Harmless for normal use; only monitoring tools are affected.", steps: &[], page: None },
    Known { provider: "Perflib", aliases: &["Microsoft-Windows-Perflib"], id: 1023, severity: Severity::Routine, title: "Performance counter DLL not loaded", meaning: "Windows couldn't load a performance counter library. Harmless for normal use; can be fixed with 'lodctr /r' if monitoring tools need it.", steps: &[], page: None },
    Known { provider: "Schannel", aliases: &["Microsoft-Windows-Schannel"], id: 36871, severity: Severity::Routine, title: "TLS credential error", meaning: "Windows couldn't create credentials for a secure (TLS) connection. Common and often harmless; matters only if a specific app can't connect securely.", steps: &[], page: None },
    Known { provider: "Schannel", aliases: &["Microsoft-Windows-Schannel"], id: 36874, severity: Severity::Routine, title: "No shared TLS cipher", meaning: "A client tried a secure connection but none of its encryption methods are allowed on this PC. Usually an old client; harmless on home PCs.", steps: &[], page: None },
    Known { provider: "Schannel", aliases: &["Microsoft-Windows-Schannel"], id: 36887, severity: Severity::Routine, title: "TLS alert received", meaning: "The other side of a secure connection sent an error and closed it. Very common background noise from apps and websites.", steps: &[], page: None },
    Known { provider: "Schannel", aliases: &["Microsoft-Windows-Schannel"], id: 36888, severity: Severity::Routine, title: "TLS alert sent", meaning: "This PC sent an error on a secure connection and closed it. Common background noise.", steps: &[], page: None },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7000, severity: Severity::Watch, title: "Service failed to start", meaning: "A Windows or app service couldn't start. The message gives the service name and reason. Often left over from uninstalled software or a missing driver.", steps: &["Check the service on the Services page.", "If it belongs to removed software, set it to Disabled.", "Reinstall the app/driver it belongs to."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7001, severity: Severity::Watch, title: "Service dependency failed", meaning: "A service didn't start because another service it needs failed first. Fix the first service and this one follows.", steps: &["Find the earlier 7000/7009/7023 event for the service it depends on."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7009, severity: Severity::Watch, title: "Service start timed out", meaning: "A service took too long (usually over 30 seconds) to start. Common on slow disks or busy startups; usually followed by 7000.", steps: &["Check disk health and startup load.", "Update or remove the software owning the service."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7011, severity: Severity::Watch, title: "Service didn't respond in time", meaning: "A service didn't respond to a request within the time limit (usually 30 seconds). Occasional is common; repeats suggest a hanging service or slow disk.", steps: &["Check which service it is; update or disable it if not needed.", "Check disk health."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7022, severity: Severity::Watch, title: "Service hung on starting", meaning: "A service started but got stuck and never finished starting.", steps: &["Restart the PC; if it repeats, update or reinstall the owning software."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7023, severity: Severity::Watch, title: "Service stopped with error", meaning: "A service ended with an error code. The message explains the error.", steps: &["Look up the named service on the Services page.", "Reinstall or update the software it belongs to."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7024, severity: Severity::Watch, title: "Service stopped with its own error", meaning: "A service ended with an error specific to that service. Meaning depends on the service.", steps: &["Check the service and its app's own logs.", "Reinstall/update the software it belongs to."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7026, severity: Severity::Watch, title: "Boot driver(s) failed to load", meaning: "One or more drivers set to load at startup did not load. Often leftover drivers from removed software or unused hardware.", steps: &["Check the listed driver names on the Drivers page.", "Remove leftovers of uninstalled software (VPN, antivirus, tools)."], page: Some("drivers") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7031, severity: Severity::Watch, title: "Service crashed (recovery set)", meaning: "A service stopped unexpectedly; Windows will take the recovery action set for it (often restart). Repeats mean the service or its app is unstable.", steps: &["Check Application Error 1000 at the same time for the crashing program.", "Update or reinstall the owning software."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7032, severity: Severity::Watch, title: "Service recovery action failed", meaning: "Windows tried to recover a crashed service (e.g. restart it) and that failed too.", steps: &["Check the service on the Services page and restart it manually.", "Reinstall the software it belongs to."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7034, severity: Severity::Watch, title: "Service crashed", meaning: "A service stopped unexpectedly. The message shows how many times this happened.", steps: &["Check Application Error 1000 at the same time for details.", "Update or reinstall the owning software."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7038, severity: Severity::Watch, title: "Service couldn't log on", meaning: "A service set to run under a specific user account couldn't log on, usually because that account's password changed.", steps: &["Update the password in the service's Log On settings."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7043, severity: Severity::Watch, title: "Service slow to shut down", meaning: "A service didn't shut down properly after being told the PC was shutting down. Can make shutdown slow.", steps: &["Update the software owning the service."], page: Some("services") },
    Known { provider: "Service Control Manager", aliases: &["Microsoft-Windows-Service Control Manager"], id: 7045, severity: Severity::Watch, title: "New service installed", meaning: "A new service or driver was installed. Normal when installing software; unknown services can indicate malware.", steps: &["Check the service name and file path are from known software."], page: Some("services") },
    Known { provider: "SideBySide", aliases: &["Microsoft-Windows-SideBySide"], id: 33, severity: Severity::Watch, title: "Missing program component", meaning: "A program couldn't start because a required component (usually a Visual C++ runtime) is missing.", steps: &["Install/repair the Microsoft Visual C++ Redistributables (x86 and x64).", "Reinstall the program."], page: Some("apps") },
    Known { provider: "SideBySide", aliases: &["Microsoft-Windows-SideBySide"], id: 59, severity: Severity::Watch, title: "Program component setup failed", meaning: "Windows couldn't prepare the components a program needs (its manifest or a referenced runtime is missing or broken). Usually paired with event 33.", steps: &["Install/repair Visual C++ Redistributables.", "Reinstall the program."], page: Some("apps") },
    Known { provider: "storahci", aliases: &["StorAHCI"], id: 129, severity: Severity::Watch, title: "Storage device was reset", meaning: "The SATA (AHCI) storage driver reset a drive because a request didn't finish in time. Repeated resets cause freezes and point to a failing drive, bad cable, power-saving issues or outdated firmware/driver.", steps: &["Check SMART on the Disk page.", "Update SSD firmware and the storage/chipset driver.", "For SATA, replace the cable; try disabling link power saving."], page: Some("storage") },
    Known { provider: "stornvme", aliases: &["StorNVMe"], id: 11, severity: Severity::Serious, title: "NVMe controller error", meaning: "The NVMe SSD's controller reported an error. Often a failing SSD, outdated SSD firmware, or overheating.", steps: &["Check SMART and temperature on the Disk page.", "Update the SSD firmware from the manufacturer.", "Back up data if errors repeat."], page: Some("storage") },
    Known { provider: "stornvme", aliases: &["StorNVMe"], id: 129, severity: Severity::Watch, title: "Storage device was reset", meaning: "The NVMe storage driver reset a drive because a request didn't finish in time. Repeated resets cause freezes and point to a failing drive, bad cable, power-saving issues or outdated firmware/driver.", steps: &["Check SMART on the Disk page.", "Update SSD firmware and the storage/chipset driver.", "For SATA, replace the cable; try disabling link power saving."], page: Some("storage") },
    Known { provider: "Tcpip", aliases: &["Microsoft-Windows-Tcpip"], id: 4199, severity: Severity::Serious, title: "IP address conflict", meaning: "Another device on the network is using the same IP address as this PC. Internet or network access will be unreliable.", steps: &["Set the adapter to obtain an IP automatically (DHCP).", "Restart the router; fix any duplicate static IPs."], page: Some("network") },
    Known { provider: "Tcpip", aliases: &["Microsoft-Windows-Tcpip"], id: 4227, severity: Severity::Watch, title: "Connection reused too quickly", meaning: "Windows couldn't open a new network connection because the same local/remote port pair was used very recently. Occasional is fine; frequent means an app opens huge numbers of connections.", steps: &["Find the program making many connections (Network page)."], page: Some("network") },
    Known { provider: "Tcpip", aliases: &["Microsoft-Windows-Tcpip"], id: 4231, severity: Severity::Serious, title: "Out of network ports", meaning: "Windows ran out of temporary network ports, so new connections fail. Usually one program leaks connections.", steps: &["Find the program with the most connections (e.g. 'netstat -ano').", "Restart or update that program."], page: Some("network") },
    Known { provider: "volmgr", aliases: &["Microsoft-Windows-Volmgr"], id: 45, severity: Severity::Watch, title: "Crash dump driver failed to load", meaning: "Windows couldn't load the driver that writes crash dump files. If a blue screen happens, no dump may be saved.", steps: &["Check pagefile and crash dump settings (System > Advanced > Startup and Recovery)."], page: Some("crashes") },
    Known { provider: "volmgr", aliases: &["Microsoft-Windows-Volmgr"], id: 46, severity: Severity::Watch, title: "Crash dump setup failed", meaning: "Windows couldn't prepare to save crash dump files at boot. Harmless by itself (common when the page file is off or small), but blue screens won't leave a dump.", steps: &["Enable a system-managed page file on C:.", "Set 'Automatic memory dump' in Startup and Recovery."], page: Some("crashes") },
    Known { provider: "volmgr", aliases: &["Microsoft-Windows-Volmgr"], id: 49, severity: Severity::Watch, title: "Page file too small for dumps", meaning: "The page file couldn't be configured for crash dumps, usually because it's disabled or too small. Crash dumps won't be saved.", steps: &["Enable a system-managed page file on the system drive."], page: Some("crashes") },
    Known { provider: "volmgr", aliases: &["Microsoft-Windows-Volmgr"], id: 161, severity: Severity::Watch, title: "Crash dump creation failed", meaning: "A blue screen happened but the crash dump file couldn't be written, often due to a small page file, low disk space, or a disk problem.", steps: &["Free space on C: and enable a system-managed page file.", "Check the disk on the Disk page."], page: Some("crashes") },
    Known { provider: "volsnap", aliases: &["Microsoft-Windows-Volsnap"], id: 25, severity: Severity::Watch, title: "Restore points deleted (space)", meaning: "Shadow copies (restore points) on a volume were deleted because their storage couldn't grow in time.", steps: &["Free disk space or increase System Protection space."], page: Some("storage") },
    Known { provider: "volsnap", aliases: &["Microsoft-Windows-Volsnap"], id: 36, severity: Severity::Watch, title: "Shadow copies aborted (limit)", meaning: "Shadow copies were aborted because their storage hit the size limit.", steps: &["Increase System Protection space or free disk space."], page: Some("storage") },
    Known { provider: "VSS", aliases: &["Microsoft-Windows-VSS"], id: 13, severity: Severity::Routine, title: "Shadow copy component unavailable", meaning: "A Volume Shadow Copy component couldn't be started. Very common and usually harmless unless backups or restore points fail.", steps: &[], page: None },
    Known { provider: "VSS", aliases: &["Microsoft-Windows-VSS"], id: 8193, severity: Severity::Watch, title: "Shadow copy error", meaning: "The Volume Shadow Copy service (used by backups and restore points) hit an unexpected error.", steps: &["Check that backups/System Restore work.", "Restart the 'Volume Shadow Copy' service."], page: Some("storage") },
    Known { provider: "VSS", aliases: &["Microsoft-Windows-VSS"], id: 8194, severity: Severity::Watch, title: "Shadow copy access denied", meaning: "The Volume Shadow Copy service got 'access denied' talking to a component. Often harmless; can break some backup software.", steps: &["Check that backups complete successfully."], page: Some("storage") },
    Known { provider: "VSS", aliases: &["Microsoft-Windows-VSS"], id: 12289, severity: Severity::Watch, title: "Shadow copy device error", meaning: "The Volume Shadow Copy service got an error from a drive. Can affect backups and restore points; sometimes caused by drives without enough free space.", steps: &["Check the named drive on the Disk page.", "Free space on the drive."], page: Some("storage") },
    Known { provider: "VSS", aliases: &["Microsoft-Windows-VSS"], id: 12302, severity: Severity::Watch, title: "Shadow copy writer problem", meaning: "The Volume Shadow Copy service found an inconsistency while contacting backup helpers (writers).", steps: &["Run 'vssadmin list writers' to find failed writers.", "Restart the PC and retry the backup."], page: Some("storage") },
    Known { provider: "Windows Error Reporting", aliases: &["Microsoft-Windows-Windows Error Reporting"], id: 1001, severity: Severity::Watch, title: "Problem report created", meaning: "Windows recorded a problem report. 'Event Name' shows the type: APPCRASH (app crash), AppHangB1 (app froze), BlueScreen, or LiveKernelEvent (driver/hardware hiccup, often graphics).", steps: &["Read 'Event Name' and the program name in the details.", "LiveKernelEvent 141/117: check the graphics driver and GPU."], page: Some("crashes") },
    Known { provider: "Wininit", aliases: &["Microsoft-Windows-Wininit"], id: 1001, severity: Severity::Watch, title: "Check Disk results at boot", meaning: "Shows the result of a disk check (chkdsk) that ran during startup. Read the text: 'no problems found' is fine; repaired or bad sectors deserve a closer look.", steps: &["Read the report for 'bad sectors' or repaired files.", "Check SMART on the Disk page."], page: Some("storage") },
];
