# PawnIO files shipped with Rigsight

Rigsight reads the processor temperature through [PawnIO](https://pawnio.eu), a signed kernel driver by namazso that
runs small signed modules and exposes them to programs through device I/O controls. These files are built into
`rigsight.exe` (`src/collect/pawnio.rs`, `src/collect/cpusensor.rs`) and are redistributed unmodified.

| File | What it is | Version and source | SHA-256 |
|------|------------|--------------------|---------|
| `PawnIO_setup.exe` | Official signed installer of the driver (Authenticode publisher: namazso). Rigsight runs it, with the user's confirmation and Windows' administrator prompt, as `PawnIO_setup.exe -install -silent`. | 2.2.0, <https://github.com/namazso/PawnIO.Setup/releases/tag/2.2.0> | `1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032` |
| `AMDFamily17.bin` | Signed module for AMD processors of families 17h–1Ah (Ryzen, Threadripper, EPYC); Rigsight uses its `ioctl_read_smn`. | 0.2.12, `release_0_2_12.zip` from <https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.12> | `dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91` |
| `IntelMSR.bin` | Signed module for Intel processors; Rigsight uses its `ioctl_read_msr`. | 0.2.12, same archive | `30a5a302283de1e080dfee99e686eca91d7e53e911095cb91a320fb961f1ce12` |
| `COPYING` | The modules' licence text (GNU LGPL 2.1), from the same archive. | 0.2.12 | `1e7e6bae5a5bde32f1ae5a7c37a082d1ab03cf89354f7f936ac40be9e39a6531` |

## Licences

- **Driver:** GNU GPL 2.0 with an exception for independent programs that talk to PawnIO only through its device I/O
  control interface, which is how Rigsight uses it. Source: <https://github.com/namazso/PawnIO>.
- **Modules:** GNU LGPL 2.1 (`COPYING`). Source: <https://github.com/namazso/PawnIO.Modules>.
- **Installer:** proprietary, redistribution allowed: "Proprietary, however redistribution of installer is allowed"
  (PawnIO.Modules wiki, "Using PawnIO Modules", Licensing considerations). Redistributed unmodified, as released and
  signed by its author. The same page recommends sending users to <https://pawnio.eu> instead of bundling.

## Updating

Download the new release files from the two pages above, check the installer's signature (publisher namazso), replace
the files here, update this table and the pinned hash in `src/collect/pawnio.rs`, and bump `INSTALLER_VERSION`.
