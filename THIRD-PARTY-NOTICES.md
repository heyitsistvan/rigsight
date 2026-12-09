# Third-party notices

Rigsight is licensed under the GNU General Public License v3.0 or later (see [LICENSE](LICENSE)). It contains the following material from others, each under its own licence.

## SMD Win

Rigsight is based on [SMD Win](https://github.com/paulchirila2026/SMDWin) by Paul Chirilă (GPL-3.0). Its design, pages, texts and diagnostic rules, and the icons it drew itself (graphics card, fan, Windows logo and the sidebar's Benchmark and Tools icons), are used under that licence.

## Fluent UI System Icons — `src/icons_data.rs`

The icons are Microsoft's Fluent UI System Icons ("regular", 24 px), taken as path data from SMD Win's `Services/FluentIcons.cs`.
https://github.com/microsoft/fluentui-system-icons

```
MIT License

Copyright (c) 2020 Microsoft Corporation

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## PawnIO — `assets/pawnio/`

The exe contains three files from the PawnIO project by namazso, redistributed unmodified; details, versions and checksums in [assets/pawnio/README.md](assets/pawnio/README.md).

- **`PawnIO_setup.exe` 2.2.0**: the official signed installer of the PawnIO driver, run only from Settings → Sensors after a confirmation. The driver is under the GNU General Public License 2.0, with an exception for independent programs that use it only through its device I/O control interface, which is how Rigsight uses it. Source: https://github.com/namazso/PawnIO. The signed installer itself is proprietary; its author allows redistributing it (PawnIO.Modules wiki, "Using PawnIO Modules", Licensing considerations: "Proprietary, however redistribution of installer is allowed").
- **`AMDFamily17.bin` and `IntelMSR.bin` (PawnIO.Modules 0.2.12)**: signed modules, under the GNU Lesser General Public License 2.1 (`PawnIO-modules-COPYING.txt` in the release zip, `assets/pawnio/COPYING` in the source). Source: https://github.com/namazso/PawnIO.Modules.

## Rust libraries

egui, eframe and egui_extras; resvg, usvg and tiny-skia (icon drawing); sysinfo, wmi, windows-rs, winreg, serde, serde_json, chrono, image, parking_lot and ureq, with their dependencies. Each is under its own licence (MIT and/or Apache-2.0, a few others for small dependencies); see each crate's page on crates.io.
