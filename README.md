# Rigsight

Rigsight is a portable PC diagnostics tool written in Rust, for answering "is this computer OK?" — hardware, temperatures, storage health, stress tests and system problems in one exe. It runs on Windows for now.

It is based on **[SMD Win](https://github.com/paulchirila2026/SMDWin)** by Paul Chirilă, and built on [egui](https://github.com/emilk/egui), `sysinfo`, WMI, PDH and the Win32 API.

> This project is not affiliated with or endorsed by the author of SMD Win. Bugs in Rigsight are Rigsight's own.

![Dashboard](docs/screenshots/dashboard.png)

## Screenshots

| Temp & Stress | Storage |
|---|---|
| ![Temp & Stress](docs/screenshots/temp-stress.png) | ![Storage](docs/screenshots/storage.png) |
| **RAM Memory** | **Settings (light theme)** |
| ![RAM Memory](docs/screenshots/ram.png) | ![Settings in the light theme](docs/screenshots/settings-light.png) |

Taken at the default window size (1480 × 960). Details that identify the test PC (model, part and serial numbers, device names, running programs) are covered with grey bars.

## Status

All 19 pages exist and work against real data. The interface uses Fluent UI System Icons, a title bar that follows the theme, Windows 11 style switches and settings rows, accent colours, and a sidebar with search that can be narrowed to icons. What each page does today:

| Page | What it does | Not yet |
|---|---|---|
| **Dashboard** | Cards on a 12-column grid with live gauges, 5-minute history and status: processor, graphics, memory, storage, network, battery and Windows, with load and temperature one above the other where both are read; to add: load per thread, top processes, clock and power, disk activity, fans and voltages, drive health. **Customize**: drag a card to move it, drag its corner to resize it, add and remove cards; the layout is saved. Outside Customize, drag the line between a card's gauges and its chart to resize the gauges, or left until they are hidden; a double-click gives them their own size again | Ping chart |
| **System Info** | Summary header (machine drawing by case type, Windows / license / power / uptime, "To check" list), one row per component with status (processor, memory slots and channels, disks with partition bars, graphics, displays, power plan and battery, network, peripherals, Windows timeline, protection chips for Defender, firewall, Secure Boot, TPM and BitLocker), then all details in cards; copy as text, HTML report | Turbo clock, P/E cores and TDP (need a processor database), Bluetooth version, screen size, PDF export. BitLocker state needs administrator rights |
| **Temp & Stress** | Test bar (processor, memory or both; stop after 3 / 10 / 30 / 60 min or never; chart length 1 / 5 / 10 min); processor and graphics cards with a temperature dial (load dial without a sensor), temperature, load and clock charts and a footer (power or base clock, voltage or sensor source, hottest core, throttling); all sensors in a table, click one to chart it; top processes; result checking, automatic stop and a throttling verdict with an explanation. Sensors come from LibreHardwareMonitor / OpenHardwareMonitor WMI, the PawnIO sensor driver (processor temperature and power), `nvidia-smi`, what each graphics card's driver reports to Windows (its temperature, the one Task Manager shows, and clocks), Windows performance counters (processor and graphics load) and ACPI thermal zones | GPU stress test, intensity setting, whole-system test, gauge min / max reset, average column, per-core expander, Turbo Boost and fan control, fans and voltages without LibreHardwareMonitor |
| **Benchmark** | Banner with checks before the test (charger, processor load, free space), progress per step while running, result summary afterwards; drawing of this computer (laptop, desktop, all-in-one or mini PC, from the detected case type) with a mark per component; general mark dial, performance class and class bar; cards for processor (single / multi thread), memory (bandwidth / latency), graphics and storage (sequential, 4K, write) with marks 1–10; copy results; saved runs in `Data\Benchmark` | Graphics and compression tests, temperatures during the test, drive picker, Turbo switch |
| **Overlay** | A small window over games and other programs with the readings you pick: frame rate, frame time and 1 % low of the program in front and its name; processor load, busiest thread, temperature, clock and power; graphics load, temperature, clock, power, video memory and fan; memory used and percent; disk read / write and active time; download and upload; battery charge, rate and time left; the time. Place (a corner or the middle of the top or bottom edge, display, margin), a row per part or one line, text size, background and text opacity, shadow, all with a live preview; an optional shortcut that shows and hides it from anywhere. It lets clicks through, takes no focus, has no taskbar button and keeps updating with Rigsight minimized. While it is on, the window's close button keeps Rigsight running in the notification area (tray): its icon opens the window again (a click, or Open in its menu) or ends Rigsight (Exit), and starting Rigsight again opens that one. The frame rate is counted from Windows' own graphics events, as PresentMon does: nothing is injected into games | Frame rate of programs that draw with Vulkan or OpenGL alone, or in a helper process (web browsers and apps built on them), frame-time graph, colours by threshold, showing it without Rigsight running |
| **Storage** | Four tabs. Overview: one card per drive (drive drawing, partitions, interface and firmware, 60-second activity with response time and busy), health strip (dial, temperature, SMART summary, usage), TRIM state and free-space shortcuts. SMART: all-drives activity, verdict card and the full attribute table with a verdict and every value explained, Windows reliability counters as fallback. Benchmark: sequential and random speed test. Space usage: folder treemap and the biggest folders | Surface scan, self-tests, Run TRIM, file-system check, clean-up recommendations, life-left estimate, 15-minute and 1-hour activity, SMART history, MFT-based space map and large-file list |
| **RAM Memory** | Usage dial with in-use and committed charts (available, cached, page file, hard faults); configuration (total, maximum, channel mode, speed and type, form factor, voltage, ECC, slots) with findings; one tile per slot with a drawn memory stick (or free slot); pattern memory test on free memory; Windows Memory Diagnostic launcher with its last result; corrected memory errors from the last 30 days; top processes | Memory timings and XMP / EXPO (Windows does not report them), separate basic / advanced tests |
| **Power** | Two tabs. Battery: charge dial and tiles, condition (charging / stuck / worn), charge history, health card (capacity now against new, maker, cycles), battery saver threshold and what it changes, apps using the battery, graphics-card power draw. Power & sleep: plan dial and plans (switch with confirmation), processor mode, boost, processor-state range and USB suspend for plugged in and on battery, screen / sleep / hibernate timeouts, power button and lid, recent sleeps / wakes / starts / stops, what keeps the PC awake (admin), fast startup / hibernate / sleep type; `powercfg` battery report | Changing timeouts, processor settings and switches (shown read-only), keep awake, reset to defaults, Power check, Ultimate plan, wake sources and wake timers tabs, whole-PC power and cost estimates |
| **Network** | Connection path with a test, traffic, adapters, diagnosis, ping monitor, traceroute, DNS lookup, port check, public IP, speed test, Wi-Fi networks | Automatic check with latencies, per-app connections, LAN scanner, LAN speed test, firewall rules, quick fixes, router admin page |
| **Applications** | Figures (programs, disk used, recent, possibly unwanted, publishers) with search; filters All / Large / Recent / Possibly unwanted / Drivers; sortable table with size bars and New / unwanted pills; side panel with the largest, recent and possibly unwanted programs, or the chosen program's details (size on disk, running processes, starts with Windows, location, uninstall command); uninstall (with confirmation), open folder, search online, copy | Program icons (letter tiles instead), update check (needs the network), Unused filter and last run (need administrator rights), signature check, change / repair |
| **Windows Services** | Counts, Key services / Non-Microsoft / All views, the state of the common switches (updates, SysMain, search index, telemetry, version hold; read-only), table with status, start type and risk labels, state filter and search; side panel with recent service problems from the event log, services of other makers, or the chosen service (description, risk, publisher, dependencies, advice); start / stop / restart (with confirmation, admin) | Turning the switches on or off, changing the start type, right-click menu, undo |
| **Process Monitor** | Processes with CPU, memory, disk and path; end process (with confirmation) | Analyzer, pinned windows |
| **Startup Manager** | Run keys and Startup folders, enable / disable with the same flag Task Manager uses (with confirmation) | Scheduled tasks |
| **Tools** | Cards: Repair Windows (SFC, DISM, CHKDSK, DNS flush, each in an administrator console after a confirmation), Clean up (temporary files older than 24 h, per-folder sizes, with confirmation), Tests & reports (memory test, System Information, Reliability Monitor, DirectX Diagnostic) and the Windows tool launchers | Reset Windows Update, print queue and icon cache; Auto-Clean, old components, hibernate file, Optimize; restore point, driver backup, BitLocker key, diagnostic package; USB monitor, shutdown timer, snapshots, history; update blocker |
| **Health Check** | Real problems only: heat, drive verdicts, free space, memory, blue screens, unexpected shutdowns, devices, battery wear / not charging, activation, old updates; score; **HTML report** (also `--report`) with an optional workshop name | PDF report, diagnostic package |
| **Event Viewer** | System and Application logs, filters, most frequent events, plain explanations for about 130 common events | — |
| **BSOD / Crash** | Blue screens from minidump headers (admin) and the event log, STOP code names and advice per code | Culprit driver (needs a stack walk of the dump) |
| **Drivers** | "Needs attention" / "All good" banner with figures, devices with problems first (the code's meaning, what to do, copy ID, search online), filters and search, Basic view by device class and Advanced sortable table, side panel with the chosen device's details; opens Device Manager and optional driver updates | Driver backup, blocking driver updates, energy estimates, kernel driver list |
| **Settings** | Theme (light, dark or following Windows), accent colour (preset colours or the Windows accent), zoom (also Ctrl + and Ctrl −, kept between runs), icons-only sidebar, °C / °F, temperature thresholds, sensor driver state and the button that enables it, smartctl path, workshop name | Start with Windows, close-button behaviour, languages other than English, background monitoring, snapshots; Mica, density, animations, sounds; alerts and notifications, GPU alert, desktop widget (the Overlay page shows readings over other windows instead), a tray icon without the overlay, sensor interval, battery saving, driver search provider |

Not included: fans and voltages on most machines (the bundled sensor driver gives the processor temperature and power; LibreHardwareMonitor running alongside gives the rest); languages other than English; a tray icon except while the overlay keeps Rigsight running with its window closed, and a desktop widget (readings over other windows are on the Overlay page); automatic update check.

## Requirements

- Windows 10 or 11, 64-bit.
- Optional, recommended: **administrator rights**. Without them the app runs, but SMART data, the crash dumps folder, some counters and every "change something" action are unavailable; the app says so where it matters, and the header has a **Run as administrator** button.
- Optional: **[smartmontools](https://www.smartmontools.org/)** (`smartctl.exe`) for drive health. It is looked for in the path set in Settings, then on `PATH`, then in `C:\Program Files\smartmontools\bin`, then in a `Tools` folder next to the exe. Without it, Windows' own reliability counters are used when running as administrator.
- Optional: the **[PawnIO](https://pawnio.eu)** sensor driver for the processor temperature and power, which Windows does not report on most machines. Its signed installer comes inside the exe: the **Enable temperature** button (where the temperature is missing on the Dashboard and Temp & Stress, and in Settings → Sensors) runs it after a confirmation and one Windows administrator prompt. Reading it needs Rigsight to run as administrator. It covers AMD processors of families 17h–1Ah (Ryzen, Threadripper and EPYC, Zen to Zen 5) and Intel processors with a digital thermal sensor. See [Sensor driver](#sensor-driver).
- Optional: **[LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor)** running (or OpenHardwareMonitor) for clocks, voltages, power and fans, and for temperatures the sensor driver does not cover. Rigsight reads its WMI sensors and prefers them when present. NVIDIA GPU sensors are read through `nvidia-smi` when the driver provides it. For other graphics cards (AMD, Intel), and NVIDIA cards without it, Rigsight shows the temperature and clocks the card's driver reports to Windows (the temperature is the one Task Manager shows); a driver that does not report them leaves them empty.

## Sensor driver

Windows gives programs the processor's load and clock but, on most machines, not its temperature or power: those are in the processor's own registers, which only a kernel driver can read. Rigsight does not have a driver of its own. It uses **PawnIO**, a signed, open-source driver by namazso that runs small signed modules and lets programs call them.

- **Nothing is installed by itself.** Settings → Sensors shows whether the driver is there. **Enable temperature** asks first; Windows then asks once for administrator permission, Rigsight restarts as administrator (if it was not already) and runs the PawnIO installer that is built into the exe (`PawnIO_setup.exe -install -silent`, version and checksum in [assets/pawnio](assets/pawnio/README.md)).
- **What Rigsight reads:** temperature and energy registers only. On AMD, through the `AMDFamily17` module, the thermal registers (Tctl / Tdie and one per CCD) and the package energy counter; on Intel, through the `IntelMSR` module, the package and per-core thermal status and the package, cores and graphics energy counters. Power is how much a counter grew in a second; it is the processor's own figure. Rigsight writes nothing to the hardware.
- **Administrator rights:** opening the driver needs them, so Rigsight shows temperatures from the driver only when it runs as administrator. Without them the same places offer **Show temperature**, which restarts Rigsight as administrator.
- **Order of sources:** LibreHardwareMonitor (when running) first, then the driver, then the ACPI thermal zone, which is a motherboard reading that is often not the processor's.
- **Removing it:** PawnIO is listed in Windows' installed apps (publisher namazso) and is uninstalled from there like any other program. The driver stays loaded until Windows restarts.
- **After a restart** Windows loads the driver by itself; nothing has to be installed again.

## Building

```
cargo build --release
```

The exe is `target\release\rigsight.exe`; it needs nothing else next to it. Published builds are made with `scripts\build-release.ps1`, which also keeps the build machine's folder paths out of the exe and writes the exe, a zip and checksums to `dist\`. Needs a recent stable Rust with the MSVC toolchain (edition 2024; developed with Rust 1.99).

```
cargo test          # the diagnostic rules (SMART verdicts, BSOD advice, battery, benchmark marks, health check, …)
```

## Command line

```
rigsight                           start the app
rigsight --page storage            start on a page (dashboard, sysinfo, stress, benchmark, overlay, storage, ram,
                                   power, network, apps, services, processes, startup, tools, health, events,
                                   crashes, drivers, settings)
rigsight --light | --dark          force the theme for this run
rigsight --report [file.html]      run the health check, write the HTML report, print its path, exit
rigsight --dump [file.json]        inventory, one live sample and SMART as JSON, exit
rigsight --screenshot out.png [--page p] [--wait secs] [--size WxH] [--ppp scale]
                                   open the window, save a screenshot after `wait` seconds, exit;
                                   --size sets the window's inner size in pixels, --ppp the UI scale
rigsight --install-sensor-driver   (as administrator) install the bundled PawnIO sensor driver on opening;
                                   what Enable temperature restarts Rigsight with after its confirmation
```

Environment variable `RIGSIGHT_NET_TAB=<tab>` (e.g. `ping`, `wifi`) opens the Network page on that tab; it exists for screenshots.

## What has been verified

On one machine (Windows 10 22H2 laptop, AMD Ryzen, NVIDIA GPU, two NVMe drives), **not elevated, without smartctl and without LibreHardwareMonitor**:

- Every page was opened and checked on screen (dark and light themes) against real data, at 1780×1120 pixels and 100 % scale; `--report` and `--dump` run from the release build.
- The overlay window, by a temporary check built into a test build: see-through background at the default opacity, placed in pixels at the top left corner on a display scaled above 100 %, out of Alt+Tab and unable to take focus (its window styles were read back; Alt+Tab itself was not looked at), back on top within 2 seconds of another always-on-top window covering it, and updating at least 4 times a second with Rigsight minimized and while Rigsight's own window was animating. The frame-rate counter started and counted the frames of two ordinary programs drawing through DirectX at the display's refresh rate; it started without administrator rights because that account is allowed to start trace sessions, which most accounts are not.
- Closing the window with the overlay on, by messages sent to a test copy (the close message, then the messages a click on the icon and the menu's Exit send): the window hid, Rigsight kept running and the overlay kept updating (4–5 times a second), and the icon was added; a click on it opened the window and removed the icon; starting Rigsight again opened the hidden one and ended within a third of a second; Exit ended Rigsight, removed the icon and stopped the frame-rate session. With the overlay off, the close button ended Rigsight, as before.
- Graphics card readings from the card's driver, by a temporary check: on the test machine's NVIDIA card they matched `nvidia-smi` (temperature within 0.1 °C, the same core and memory clock), and with `nvidia-smi` left out the sampler filled the card's temperature and clocks from them.
- 280 unit tests: the diagnostic rules (SMART verdicts, BSOD advice, battery condition, benchmark scales, throttling), the health check, the parsers (smartctl JSON, event XML, dump headers, DNS packets, …) and small real runs of the disk, memory and processor test kernels.

Not verified yet:

- **Administrator paths:** real SMART data through smartctl, minidump parsing, TPM, `powercfg /requests`, the Windows reliability-counter fallback — covered by unit tests only.
- **Sensors:** processor temperature through the PawnIO driver was read on the test machine (AMD Ryzen, family 19h) as administrator; it is not yet compared with an independent reading there, and processor power through the driver has not been seen on real hardware yet. The Intel path is untested on hardware. The LibreHardwareMonitor / OpenHardwareMonitor and ACPI thermal-zone readers returned nothing on the test machine (it has neither), so fans and voltages are untested on real hardware. Graphics card readings from the driver were only seen on an NVIDIA card: whether a given AMD or Intel driver reports them was not seen (Task Manager shows a "GPU Temperature" when it does), nor whether reading them keeps the second graphics chip of a laptop from powering down when nothing else reads it.
- **Long-running tests from the window:** the stress test, benchmark, memory test and disk speed test were only run as small unit-test runs, never to completion from the UI of this build.
- **Clicks:** screens were checked through screenshots, which cannot click. What only a click shows was not seen on screen: the title bar changing colour when the theme is switched while the window is open (it is right at start-up in both themes), a sensor row's highlight in Temp & Stress, the sidebar search filtering as you type, and moving a dashboard card with the mouse (resizing one was seen in a recording; moving, resizing and removing cards are unit-tested on egui, the grid rules — making room, floating up, adding — on their own), the line beside a card's gauges (dragging it, hiding the gauges, Escape and the double-click are unit-tested on egui), and the Zoom buttons and shortcuts (a saved zoom was seen applied at start-up; following Ctrl − and saving it is unit-tested on egui).
- **Overlay in games:** a frame rate shown on the overlay itself (during the checks the program in front was Rigsight, which draws with OpenGL, so it showed "—"), the frame rate of a real game, the overlay over a game in borderless full screen (over one older game in exclusive full screen it did not show; why was not confirmed), and the case where Windows refuses the frame-rate session to an account that is not an administrator (the page then says so) were not seen. The shortcut was registered with Windows and a shortcut message sent to Rigsight switched the overlay on, but no real key press was tried. Only one display was connected. The notification-area icon was not clicked with the mouse, so its menu and the notice shown the first time were not seen, nor the icon coming back after Explorer restarts, nor an elevated Rigsight opened by starting one that is not.
- **Actions that change the system or use the network** were deliberately never executed during development: service start/stop, end process, startup toggle, uninstall, power-plan switch, temp-file clean-up, SFC/DISM/CHKDSK, ping/DNS/traceroute/speed test/public IP. Each one only runs from its button, and the ones that change something ask first.

Known limitations: the overlay exists only while Rigsight runs (with the overlay on, closing the window keeps it running in the notification area; Exit there ends it), and Windows draws nothing over a game in exclusive full screen, so there it shows only in borderless or windowed mode. A blue screen and the unexpected restart it causes are matched by time (within 30 minutes) so they count once; if the PC stayed off for longer after a crash, the Health Check may list it as both. The suspected driver of a crash is not identified (that needs a stack walk of the dump). During development the app exited with an error twice in about fifty screenshot runs and the cause was not found; such an exit now writes `Data\crash.log`, which is what is needed to fix it.

## Data and privacy

- Everything the app writes (settings, reports, benchmark results) goes to a `Data` folder next to the exe, so it can run from a USB stick. If that folder is not writable, `%LOCALAPPDATA%\rigsight` is used.
- While the overlay shows a frame-rate reading, Rigsight listens to Windows' graphics events (which program presented a frame, and when) through a trace session named "Rigsight frame rate", stopped when the reading is hidden or Rigsight exits (after a crash: the next time it shows a frame rate, or when Windows restarts). Nothing from it is saved.
- The app makes **no network connection on its own**. Network tests (ping, DNS, speed test, …) run only when their button is pressed.
- Nothing on the system is changed without a button press and a confirmation dialog that says what will happen.
- Child processes (smartctl, nvidia-smi, Windows tools) are started without a console window.
- If the app crashes, the error and where it happened are added to `Data\crash.log`. Nothing is sent anywhere; attach that file to a bug report if you want to.

## Credits and license

- Made by [Pixobit Solutions](https://pixobit.eu). Source code: [github.com/heyitsistvan/rigsight](https://github.com/heyitsistvan/rigsight).
- **SMD Win** © Paul Chirilă — design, pages, texts and the diagnostic rules Rigsight follows (SMART verdicts, BSOD advice, battery condition, benchmark scales, throttling explanations…). Files based on a specific SMD Win file say so in their header.
- Rigsight is licensed, like SMD Win, under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE).
- Icons: **Fluent UI System Icons** © 2020 Microsoft Corporation (MIT), as used by SMD Win, plus SMD Win's own drawings in the same style.
- Libraries: egui/eframe/egui_extras, resvg, sysinfo, wmi, windows-rs, winreg, serde, chrono, image, parking_lot, ureq — each under its own license (MIT / Apache-2.0).
- Full notices: [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
