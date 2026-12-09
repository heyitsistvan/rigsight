// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! PawnIO, a signed kernel driver by namazso that runs small signed modules: the way Rigsight reads processor
//! temperature registers. This module talks to the driver and installs it; [`super::cputemp`] decides what to read.
//!
//! Opening the device normally needs administrator rights. Nothing here installs or starts anything unless
//! [`install`] is called, and that asks the user first through the UAC prompt.

use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_INVALID_PARAMETER, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::{PCWSTR, w};

const DEVICE_PATH: &str = r"\\?\GLOBALROOT\Device\PawnIO";
/// CTL_CODE(0xA1B2, 0x821, METHOD_BUFFERED, FILE_ANY_ACCESS): load a signed module into this handle.
const IOCTL_LOAD: u32 = 0xA1B2_2084;
/// CTL_CODE(0xA1B2, 0x841, METHOD_BUFFERED, FILE_ANY_ACCESS): call a function of the loaded module.
const IOCTL_EXECUTE: u32 = 0xA1B2_2104;
/// An execute request starts with the function name in a NUL-padded field of this size.
const NAME_LEN: usize = 32;

/// The PawnIO version of the installer bundled in Rigsight.
pub const INSTALLER_VERSION: &str = "2.2.0";
/// PawnIO_setup.exe, unmodified and signed by its author (see assets/pawnio/README.md). Its SHA-256 is pinned in the
/// tests below.
static INSTALLER: &[u8] = include_bytes!("../../assets/pawnio/PawnIO_setup.exe");

// ───────────────────────────── device ─────────────────────────────

/// An open handle to the PawnIO device. Each handle holds at most one loaded module; the handle closes on drop.
pub struct Device(HANDLE);

// SAFETY: a kernel handle can be used and closed from any thread.
unsafe impl Send for Device {}

impl Device {
    /// Opens the device. The error is a Win32 code: 2 or 3 when the driver is not installed or not running, 5 without
    /// administrator rights.
    pub fn open() -> Result<Device, u32> {
        let path = wide(DEVICE_PATH);
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| win32_code(&e))?;
        Ok(Device(handle))
    }

    /// Loads a signed module into this handle. A module that refuses the processor fails with 50 (not supported).
    pub fn load(&self, module: &[u8]) -> Result<(), u32> {
        let len = u32::try_from(module.len()).map_err(|_| ERROR_INVALID_PARAMETER.0)?;
        let mut returned = 0u32;
        unsafe { DeviceIoControl(self.0, IOCTL_LOAD, Some(module.as_ptr().cast()), len, None, 0, Some(&mut returned), None) }
            .map_err(|e| win32_code(&e))
    }

    /// Calls `name` in the loaded module with `args` and returns up to `out_len` values (fewer if the function wrote
    /// fewer).
    pub fn execute(&self, name: &str, args: &[i64], out_len: usize) -> Result<Vec<i64>, u32> {
        let input = execute_input(name, args).ok_or(ERROR_INVALID_PARAMETER.0)?;
        let in_len = u32::try_from(input.len()).map_err(|_| ERROR_INVALID_PARAMETER.0)?;
        let out_bytes = out_len.checked_mul(8).and_then(|n| u32::try_from(n).ok()).ok_or(ERROR_INVALID_PARAMETER.0)?;
        let mut out = vec![0i64; out_len];
        let out_ptr = if out_len == 0 { None } else { Some(out.as_mut_ptr().cast()) };
        let mut returned = 0u32;
        unsafe { DeviceIoControl(self.0, IOCTL_EXECUTE, Some(input.as_ptr().cast()), in_len, out_ptr, out_bytes, Some(&mut returned), None) }
            .map_err(|e| win32_code(&e))?;
        out.truncate(returned as usize / 8);
        Ok(out)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The execute request: the function name NUL-padded to 32 bytes, then each argument as 8 little-endian bytes.
/// None for a name the driver could not take (empty, not ASCII, a NUL inside, or longer than 31 bytes).
fn execute_input(name: &str, args: &[i64]) -> Option<Vec<u8>> {
    if name.is_empty() || !name.is_ascii() || name.contains('\0') || name.len() >= NAME_LEN {
        return None;
    }
    let mut buf = vec![0u8; NAME_LEN + args.len() * 8];
    buf[..name.len()].copy_from_slice(name.as_bytes());
    for (i, a) in args.iter().enumerate() {
        let at = NAME_LEN + i * 8;
        buf[at..at + 8].copy_from_slice(&a.to_le_bytes());
    }
    Some(buf)
}

/// The Win32 code inside a windows-rs error (HRESULT_FROM_WIN32 undone); any other HRESULT is returned as it is.
fn win32_code(e: &windows::core::Error) -> u32 {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 { hr & 0xFFFF } else { hr }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ───────────────────────────── installed? ─────────────────────────────

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO";
const SERVICE_KEY: &str = r"SYSTEM\CurrentControlSet\Services\PawnIO";

/// The installed PawnIO version from its uninstall entry (64-bit registry view, then 32-bit); `Some("")` when only the
/// driver's service is registered; None when PawnIO is not installed.
pub fn installed_version() -> Option<String> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        let version = hklm.open_subkey_with_flags(UNINSTALL_KEY, KEY_READ | view).and_then(|k| k.get_value::<String, _>("DisplayVersion"));
        if let Ok(v) = version {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_owned());
            }
        }
    }
    hklm.open_subkey_with_flags(SERVICE_KEY, KEY_READ).ok().map(|_| String::new())
}

// ───────────────────────────── install ─────────────────────────────

/// What came of [`install`].
#[derive(Clone, Debug, PartialEq)]
pub enum InstallOutcome {
    Installed,
    /// Installed, but Windows has to restart before the driver can be used.
    RestartNeeded,
    /// The user said no at the UAC prompt.
    Cancelled,
    /// A plain sentence saying what went wrong, with the error or exit code.
    Failed(String),
}

/// Installs the bundled PawnIO silently, asking for administrator rights through the UAC prompt. Blocks until the
/// installer has finished, so call it from a worker thread.
///
/// The installer is written to a new folder under %TEMP%, read back through a handle that lets nobody else write it,
/// compared with the copy inside Rigsight, and started while that handle is still open; it is deleted afterwards.
pub fn install() -> InstallOutcome {
    let dir = match make_temp_dir() {
        Ok(d) => d,
        Err(e) => return InstallOutcome::Failed(format!("Could not create a temporary folder for the PawnIO installer ({}).", io_detail(&e))),
    };
    let exe = dir.join("PawnIO_setup.exe");
    let outcome = write_check_and_run(&exe);
    let _ = std::fs::remove_file(&exe);
    let _ = std::fs::remove_dir(&dir);
    outcome
}

fn write_check_and_run(exe: &Path) -> InstallOutcome {
    let guard = match write_and_verify(exe, INSTALLER) {
        Ok(g) => g,
        Err(failed) => return failed,
    };
    // ShellExecuteEx may hand the work to shell extensions, which want COM on the calling thread.
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let started = launch_elevated(exe);
    drop(guard);
    let outcome = match started {
        Err(code) => outcome_for_launch_error(code),
        Ok(process) if process.0.is_null() => InstallOutcome::Failed("The PawnIO installer did not start.".to_owned()),
        Ok(process) => wait_for_exit(process),
    };
    if com {
        unsafe { CoUninitialize() };
    }
    outcome
}

/// Writes `bytes` to the new file `exe`, reopens it sharing read access only, and checks what is on disk against
/// `bytes`. While the returned handle is open nothing else can change, replace or delete the file, so keep it until
/// the installer has started.
fn write_and_verify(exe: &Path, bytes: &[u8]) -> Result<std::fs::File, InstallOutcome> {
    let written = std::fs::OpenOptions::new().write(true).create_new(true).open(exe).and_then(|mut f| f.write_all(bytes));
    if let Err(e) = written {
        return Err(InstallOutcome::Failed(format!("Could not write the PawnIO installer to the temporary folder ({}).", io_detail(&e))));
    }
    let mut guard = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(exe)
        .map_err(|e| InstallOutcome::Failed(format!("Could not reopen the PawnIO installer to check it ({}).", io_detail(&e))))?;
    let mut on_disk = Vec::with_capacity(bytes.len());
    if guard.read_to_end(&mut on_disk).is_err() || on_disk != bytes {
        return Err(InstallOutcome::Failed("The PawnIO installer on disk did not match the copy inside Rigsight, so it was not run.".to_owned()));
    }
    Ok(guard)
}

/// Starts `exe -install -silent` through the UAC prompt and returns its process handle once the process exists.
fn launch_elevated(exe: &Path) -> Result<HANDLE, u32> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: w!("-install -silent"),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| win32_code(&e))?;
    Ok(info.hProcess)
}

fn wait_for_exit(process: HANDLE) -> InstallOutcome {
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    let mut code = 0u32;
    let read = unsafe {
        WaitForSingleObject(process, INFINITE);
        let read = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        read
    };
    match read {
        Ok(()) => outcome_for_exit(code),
        Err(e) => InstallOutcome::Failed(format!("Could not read the PawnIO installer's result (error {}).", win32_code(&e))),
    }
}

fn outcome_for_exit(code: u32) -> InstallOutcome {
    match code {
        0 => InstallOutcome::Installed,
        3010 => InstallOutcome::RestartNeeded,
        c if c >= 0x1_0000 => InstallOutcome::Failed(format!("The PawnIO installer stopped with exit code 0x{c:08X}.")),
        c => InstallOutcome::Failed(format!("The PawnIO installer stopped with exit code {c}.")),
    }
}

fn outcome_for_launch_error(code: u32) -> InstallOutcome {
    if code == ERROR_CANCELLED.0 {
        InstallOutcome::Cancelled
    } else {
        InstallOutcome::Failed(format!("Could not start the PawnIO installer (error {code})."))
    }
}

/// A new, empty folder `%TEMP%\Rigsight-PawnIO-<16 hex>`, named from the time and process id.
fn make_temp_dir() -> std::io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let mut seed = nanos ^ u64::from(std::process::id()).rotate_left(32);
    let mut last = None;
    for _ in 0..8 {
        seed = splitmix64(seed);
        let dir = base.join(temp_dir_name(seed));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::AlreadyExists)))
}

fn temp_dir_name(seed: u64) -> String {
    format!("Rigsight-PawnIO-{seed:016x}")
}

/// One step of SplitMix64: spreads time and pid bits over the whole name.
fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn io_detail(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => format!("error {code}"),
        None => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SHA-256 of assets/pawnio/PawnIO_setup.exe (PawnIO 2.2.0, signed by namazso). Change it only together with the
    /// file, after checking the new file's signature.
    const INSTALLER_SHA256: &str = "1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032";

    #[test]
    fn embedded_installer_is_the_pinned_build() {
        use sha2::{Digest, Sha256};
        let hex: String = Sha256::digest(INSTALLER).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, INSTALLER_SHA256);
        assert_eq!(INSTALLER.len(), 3_410_960);
    }

    #[test]
    fn readme_names_the_bundled_version() {
        let readme = include_str!("../../assets/pawnio/README.md");
        assert!(readme.contains(INSTALLER_VERSION));
        assert!(readme.contains(INSTALLER_SHA256));
    }

    #[test]
    fn execute_input_layout() {
        let b = execute_input("ioctl_read_smn", &[0x0005_9800, -1]).unwrap();
        assert_eq!(b.len(), 32 + 2 * 8);
        assert_eq!(&b[..14], b"ioctl_read_smn");
        assert!(b[14..32].iter().all(|&x| x == 0));
        assert_eq!(&b[32..40], &[0x00, 0x98, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(&b[40..48], &[0xFF; 8]);
        // no arguments: just the name field
        assert_eq!(execute_input("ioctl_read_msr", &[]).unwrap().len(), 32);
        // the name must leave room for its terminating NUL
        assert_eq!(execute_input(&"x".repeat(31), &[]).unwrap()[31], 0);
        assert!(execute_input(&"x".repeat(32), &[]).is_none());
        assert!(execute_input("", &[]).is_none());
        assert!(execute_input("ioctl_é", &[]).is_none());
        assert!(execute_input("a\0b", &[]).is_none());
    }

    #[test]
    fn win32_codes_come_out_of_hresults() {
        use windows::core::{Error, HRESULT};
        assert_eq!(win32_code(&Error::from_hresult(HRESULT(0x8007_0005_u32 as i32))), 5);
        assert_eq!(win32_code(&Error::from_hresult(HRESULT(0x8007_04C7_u32 as i32))), 1223);
        assert_eq!(win32_code(&Error::from_hresult(HRESULT(0x8000_FFFF_u32 as i32))), 0x8000_FFFF);
    }

    #[test]
    fn install_outcomes() {
        assert_eq!(outcome_for_exit(0), InstallOutcome::Installed);
        assert_eq!(outcome_for_exit(3010), InstallOutcome::RestartNeeded);
        assert_eq!(outcome_for_exit(1603), InstallOutcome::Failed("The PawnIO installer stopped with exit code 1603.".to_owned()));
        assert_eq!(outcome_for_exit(0xC000_0005), InstallOutcome::Failed("The PawnIO installer stopped with exit code 0xC0000005.".to_owned()));
        assert_eq!(outcome_for_launch_error(1223), InstallOutcome::Cancelled);
        assert_eq!(outcome_for_launch_error(2), InstallOutcome::Failed("Could not start the PawnIO installer (error 2).".to_owned()));
        // Only the signature is checked: running the installer is never part of the tests.
        let _: fn() -> InstallOutcome = install;
    }

    #[test]
    fn temp_folder_names() {
        let a = temp_dir_name(splitmix64(1));
        let b = temp_dir_name(splitmix64(2));
        assert_ne!(a, b);
        let hex = a.strip_prefix("Rigsight-PawnIO-").unwrap();
        assert_eq!(hex.len(), 16);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(temp_dir_name(0xAB), "Rigsight-PawnIO-00000000000000ab");
    }

    #[test]
    fn installer_file_is_checked_and_locked() {
        // Exercises the file half of install() on a few test bytes; nothing is started.
        let dir = make_temp_dir().unwrap();
        assert!(dir.file_name().unwrap().to_string_lossy().starts_with("Rigsight-PawnIO-"));
        let exe = dir.join("PawnIO_setup.exe");
        let guard = write_and_verify(&exe, b"MZ not an installer").unwrap();
        // While the guard is open, nobody can write, replace or delete the file, but reading (as starting a process
        // does) still works.
        assert!(std::fs::OpenOptions::new().write(true).open(&exe).is_err());
        assert!(std::fs::remove_file(&exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ not an installer");
        drop(guard);
        // A file that is already there is never reused.
        assert!(matches!(write_and_verify(&exe, b"MZ"), Err(InstallOutcome::Failed(_))));
        std::fs::remove_file(&exe).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn installed_version_does_not_panic() {
        // Reads two registry keys; on a PC without PawnIO this is None.
        println!("PawnIO installed version: {:?}", installed_version());
    }
}
