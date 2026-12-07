# Rigsight

Rigsight is a portable PC diagnostics tool written in Rust, for answering "is this computer OK?" — hardware, temperatures, storage health, stress tests and system problems in one exe. It runs on Windows for now.

Rigsight is an unofficial re-implementation of **[SMD Win](https://github.com/paulchirila2026/SMDWin)** by Paul Chirilă. The original is a WPF/.NET application of about 150,000 lines. Rigsight keeps its layout, pages and diagnostic rules, and re-writes them on [egui](https://github.com/emilk/egui), `sysinfo`, WMI, PDH and the Win32 API. It is a **partial port**: what is not ported yet is listed below, so nothing in the app pretends to do something it does not.

> This project is not affiliated with or endorsed by the author of SMD Win. Bugs in Rigsight are Rigsight's, not the original's.

## Status

All 18 pages of the original's sidebar exist and work against real data. What each one does in Rigsight:

| Page | Ported | Not ported (yet) |
|---|---|---|
| **Dashboard** | One card per component (processor, graphics, memory, storage, network, battery, Windows) with live gauges, 10-minute history and status | — |
| **System Info** | System, processor, board and firmware (UEFI, Secure Boot, TPM), Windows (version, activation, last update), graphics, memory modules, disks and partitions, network adapters, battery, audio and Bluetooth; copy as text | Drawings of the detected hardware, PDF export |
| **Temp & Stress** | Live sensors (from LibreHardwareMonitor / OpenHardwareMonitor WMI, `nvidia-smi`, ACPI thermal zones); processor, memory and combined stress tests with result checking and automatic stop; throttling verdict with an explanation; sensor table with charts | GPU stress test, Turbo Boost / boost-mode switch, sensors that need the kernel driver |
| **Benchmark** | Processor single / multi thread, memory bandwidth / latency, system drive sequential and 4K; marks 1–10 on the original's scales, performance class, checks before the test, saved runs in `Data\Benchmark` | Graphics benchmark, compression test |
| **Storage** | Per-drive health from SMART (via `smartctl`, SATA and NVMe) with the original's verdict rules and every value explained; Windows reliability counters as fallback; activity; speed test; space usage by folder | Surface scan, SMART history, MFT-based space map and large-file list |
| **RAM Memory** | Use and commit, modules and slots, configuration, pattern memory test on free memory, Windows Memory Diagnostic launcher, top processes | — |
| **Power** | Battery condition (charging / stuck / worn, from the original's rules), health and cycles, charge history while the page is open, power plans (switch with confirmation), fast startup / hibernate, what keeps the PC awake (admin), recent sleeps / wakes / starts / stops, `powercfg` battery report | Wake timeline chart |
| **Network** | Connection path with a test, traffic, adapters, diagnosis, ping monitor, traceroute, DNS lookup, port check, public IP, speed test, Wi-Fi networks | LAN scanner, LAN speed test, firewall rules, per-app traffic (ETW) |
| **Applications** | Installed programs with size, age, publisher; sort and search; uninstall (with confirmation) | Update check |
| **Windows Services** | All services with filters and search; start / stop / restart (with confirmation, admin) | Safe-change presets |
| **Process Monitor** | Processes with CPU, memory, disk and path; end process (with confirmation) | — |
| **Startup Manager** | Run keys and Startup folders, enable / disable with the same flag Task Manager uses (with confirmation) | Scheduled tasks |
| **Tools** | Windows tool launchers; SFC, DISM, CHKDSK, DNS flush in an administrator console (with confirmation); temporary files older than 24 h (with confirmation) | Optimize, Auto-Clean, update blocker, "before a reinstall" helpers |
| **Health Check** | Real problems only: heat, drive verdicts, free space, memory, blue screens, unexpected shutdowns, devices, battery wear / not charging, activation, old updates; score; **HTML report** (also `--report`) with an optional workshop name | PDF report, diagnostic package |
| **Event Viewer** | System and Application logs, filters, most frequent events, plain explanations for about 130 common events | — |
| **BSOD / Crash** | Blue screens from minidump headers (admin) and the event log, STOP code names and the original's advice per code | Culprit driver (needs a stack walk of the dump) |
| **Drivers** | Devices with problems first (with the code's meaning and what to do), installed drivers by class, old / non-Microsoft filters | — |
| **Settings** | Theme, °C / °F, temperature thresholds, smartctl path, workshop name | Languages other than English, tray icon, desktop widget |

Not ported at all: the kernel-driver sensor stack (LibreHardwareMonitor library + PawnIO), so CPU temperature and fans on many machines need LibreHardwareMonitor running alongside; the four UI languages (English only); system tray and widget; automatic update check.

## Requirements

- Windows 10 or 11, 64-bit.
- Optional, recommended: **administrator rights**. Without them the app runs, but SMART data, the crash dumps folder, some counters and every "change something" action are unavailable; the app says so where it matters, and the header has a **Run as administrator** button.
- Optional: **[smartmontools](https://www.smartmontools.org/)** (`smartctl.exe`) for drive health. It is looked for in the path set in Settings, then on `PATH`, then in `C:\Program Files\smartmontools\bin`, then in a `Tools` folder next to the exe. Without it, Windows' own reliability counters are used when running as administrator.
- Optional: **[LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor)** running (or OpenHardwareMonitor) for CPU temperature, clocks, voltages and fans on machines where Windows itself does not report them. Rigsight reads its WMI sensors; it does not ship a kernel driver. NVIDIA GPU sensors are read through `nvidia-smi` when the driver provides it.

## Building

```
cargo build --release
```

The exe is `target\release\rigsight.exe`; it needs nothing else next to it. Needs a recent stable Rust with the MSVC toolchain (edition 2024; developed with Rust 1.99).

```
cargo test          # the diagnostic rules (SMART verdicts, BSOD advice, battery, benchmark marks, health check, …)
```

## Command line

```
rigsight                           start the app
rigsight --page storage            start on a page (dashboard, sysinfo, stress, benchmark, storage, ram, power,
                                   network, apps, services, processes, startup, tools, health, events, crashes,
                                   drivers, settings)
rigsight --light | --dark          force the theme for this run
rigsight --report [file.html]      run the health check, write the HTML report, print its path, exit
rigsight --dump [file.json]        inventory, one live sample and SMART as JSON, exit
rigsight --screenshot out.png [--page p] [--wait secs]
                                   open the window, save a screenshot after `wait` seconds, exit
```

Environment variable `RIGSIGHT_NET_TAB=<tab>` (e.g. `ping`, `wifi`) opens the Network page on that tab; it exists for screenshots.

## What has been verified

On one machine (Windows 10 22H2 laptop, AMD Ryzen, NVIDIA GPU, two NVMe drives), **not elevated, without smartctl and without LibreHardwareMonitor**:

- Every page was opened and checked on screen (dark and light themes) against real data; `--report` and `--dump` run from the release build.
- 105 unit tests: the ported rules (SMART verdicts, BSOD advice, battery condition, benchmark scales, throttling), the health check, the parsers (smartctl JSON, event XML, dump headers, DNS packets, …) and small real runs of the disk, memory and processor test kernels.

Not verified yet:

- **Administrator paths:** real SMART data through smartctl, minidump parsing, TPM, `powercfg /requests`, the Windows reliability-counter fallback — covered by unit tests only.
- **Sensors:** the LibreHardwareMonitor / OpenHardwareMonitor and ACPI thermal-zone readers returned nothing on the test machine (it has neither), so CPU temperature, fans and voltages are untested on real hardware.
- **Long-running tests from the window:** the stress test, benchmark, memory test and disk speed test were only run as small unit-test runs, never to completion from the UI of this build.
- **Actions that change the system or use the network** were deliberately never executed during development: service start/stop, end process, startup toggle, uninstall, power-plan switch, temp-file clean-up, SFC/DISM/CHKDSK, ping/DNS/traceroute/speed test/public IP. Each one only runs from its button, and the ones that change something ask first.

Known limitations: a blue screen and the unexpected restart it causes are matched by time (within 30 minutes) so they count once; if the PC stayed off for longer after a crash, the Health Check may list it as both. The suspected driver of a crash is not identified (that needs a stack walk of the dump).

## Data and privacy

- Everything the app writes (settings, reports, benchmark results) goes to a `Data` folder next to the exe, so it can run from a USB stick. If that folder is not writable, `%LOCALAPPDATA%\rigsight` is used.
- The app makes **no network connection on its own**. Network tests (ping, DNS, speed test, …) run only when their button is pressed.
- Nothing on the system is changed without a button press and a confirmation dialog that says what will happen.
- Child processes (smartctl, nvidia-smi, Windows tools) are started without a console window.

## Credits and license

- **SMD Win** © Paul Chirilă — design, pages, texts and the diagnostic rules Rigsight follows (SMART verdicts, BSOD advice, battery condition, benchmark scales, throttling explanations…). Files that port a specific original file say so in their header.
- Rigsight is licensed, like the original, under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE).
- Libraries: egui/eframe, sysinfo, wmi, windows-rs, winreg, serde, chrono, image, parking_lot, ureq — each under its own license (MIT / Apache-2.0).
