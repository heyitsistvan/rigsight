// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Windows services (WMI Win32_Service) and start / stop through the Service Control Manager.
//! Control is only ever called from a button the user pressed and confirmed.

use crate::wmiq::{self, RowExt};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOP, SERVICE_STOPPED, StartServiceW,
};
use windows::core::{HSTRING, PCWSTR};

#[derive(Clone, Debug, Default)]
pub struct ServiceInfo {
    pub name: String,
    pub display: String,
    /// "Running", "Stopped", "Start Pending", …
    pub state: String,
    /// "Auto", "Manual", "Disabled", "Boot", "System"
    pub start_mode: String,
    pub delayed: bool,
    pub exit_code: u32,
    pub service_exit_code: u32,
    pub pid: u32,
    pub path: String,
    pub description: String,
    pub account: String,
}

impl ServiceInfo {
    pub fn running(&self) -> bool {
        self.state.eq_ignore_ascii_case("Running")
    }

    pub fn stopped(&self) -> bool {
        self.state.eq_ignore_ascii_case("Stopped")
    }

    /// Set to start automatically, not running, and it stopped with an error
    /// (0 = no error, 1077 = never started since boot).
    pub fn is_problem(&self) -> bool {
        self.start_mode.eq_ignore_ascii_case("Auto") && self.stopped() && self.exit_code != 0 && self.exit_code != 1077
    }

    pub fn start_label(&self) -> String {
        match self.start_mode.to_ascii_lowercase().as_str() {
            "auto" if self.delayed => "Automatic (delayed)".into(),
            "auto" => "Automatic".into(),
            "manual" => "Manual".into(),
            "disabled" => "Disabled".into(),
            "boot" => "Boot".into(),
            "system" => "System".into(),
            _ => crate::util::or_dash(&self.start_mode),
        }
    }

    /// "Stopped with error 1067" etc. for problem services.
    pub fn exit_text(&self) -> String {
        match self.exit_code {
            0 => "—".into(),
            1066 => format!("Service-specific error {}", self.service_exit_code),
            c => format!("Windows error {c} ({})", std::io::Error::from_raw_os_error(c as i32)),
        }
    }
}

/// Every service, sorted by display name.
pub fn all() -> Result<Vec<ServiceInfo>, String> {
    let rows = wmiq::query("SELECT * FROM Win32_Service")?;
    let mut out: Vec<ServiceInfo> = rows
        .iter()
        .map(|r| {
            let name = r.s("Name");
            let display = r.s("DisplayName");
            ServiceInfo {
                display: if display.trim().is_empty() { name.clone() } else { display },
                name,
                state: r.s("State"),
                start_mode: r.s("StartMode"),
                delayed: r.b("DelayedAutoStart").unwrap_or(false),
                exit_code: r.u("ExitCode").unwrap_or(0) as u32,
                service_exit_code: r.u("ServiceSpecificExitCode").unwrap_or(0) as u32,
                pid: r.u("ProcessId").unwrap_or(0) as u32,
                path: r.s("PathName"),
                description: r.s("Description"),
                account: r.s("StartName"),
            }
        })
        .collect();
    out.sort_by_key(|s| s.display.to_lowercase());
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Action::Start => "Start",
            Action::Stop => "Stop",
            Action::Restart => "Restart",
        }
    }
}

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

fn friendly(e: windows::core::Error) -> String {
    if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
        "Access denied — run Rigsight as administrator to start or stop services.".into()
    } else {
        e.message()
    }
}

fn state_of(svc: &Sc) -> Result<SERVICE_STATUS_CURRENT_STATE, String> {
    let mut st = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(svc.0, &mut st) }.map_err(friendly)?;
    Ok(st.dwCurrentState)
}

fn wait_for(svc: &Sc, target: SERVICE_STATUS_CURRENT_STATE, timeout: Duration) -> Result<(), String> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if state_of(svc)? == target {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("The service did not respond in time; it may still be changing state.".into())
}

fn stop(svc: &Sc) -> Result<(), String> {
    if state_of(svc)? == SERVICE_STOPPED {
        return Ok(());
    }
    let mut st = SERVICE_STATUS::default();
    unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut st) }.map_err(friendly)?;
    wait_for(svc, SERVICE_STOPPED, Duration::from_secs(30))
}

fn start(svc: &Sc) -> Result<(), String> {
    if state_of(svc)? == SERVICE_RUNNING {
        return Ok(());
    }
    unsafe { StartServiceW(svc.0, None) }.map_err(friendly)?;
    wait_for(svc, SERVICE_RUNNING, Duration::from_secs(30))
}

/// Starts, stops or restarts a service and waits (up to 30 s per step) for it to get there.
pub fn control(name: &str, action: Action) -> Result<(), String> {
    let scm = Sc(unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }.map_err(friendly)?);
    let svc = Sc(unsafe { OpenServiceW(scm.0, &HSTRING::from(name), SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS) }.map_err(friendly)?);
    match action {
        Action::Start => start(&svc),
        Action::Stop => stop(&svc),
        Action::Restart => {
            stop(&svc)?;
            start(&svc)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problem_rule() {
        let mut s = ServiceInfo { start_mode: "Auto".into(), state: "Stopped".into(), exit_code: 1067, ..Default::default() };
        assert!(s.is_problem());
        s.exit_code = 1077;
        assert!(!s.is_problem());
        s.exit_code = 1067;
        s.start_mode = "Manual".into();
        assert!(!s.is_problem());
        s.delayed = true;
        s.start_mode = "Auto".into();
        assert_eq!(s.start_label(), "Automatic (delayed)");
    }
}
