// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Turning the processor temperature on, from a button wherever it is missing. The bundled PawnIO driver is installed
//! after a confirmation; when Rigsight is not running as administrator it restarts itself elevated and installs from
//! there, so Windows asks only once.

use crate::collect::cpusensor::{self, SensorDriver};
use crate::collect::pawnio::{self, InstallOutcome};
use crate::widgets::{self, Confirm, Status};
use egui::Ui;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};

/// Passed to the administrator copy of Rigsight started by the button, after the user confirmed in the normal one:
/// it installs the driver as soon as it opens.
pub const INSTALL_ARG: &str = "--install-sensor-driver";

const TAG: &str = "enable-sensor-driver";

struct State {
    confirm: Option<Confirm>,
    /// The installer while it runs: its outcome arrives here.
    installing: Option<Receiver<InstallOutcome>>,
}

static STATE: Mutex<State> = Mutex::new(State { confirm: None, installing: None });
static INSTALL_ON_START: AtomicBool = AtomicBool::new(false);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// For `INSTALL_ARG`: install as soon as the window is up.
pub fn install_on_start() {
    INSTALL_ON_START.store(true, Ordering::Relaxed);
}

pub fn installing() -> bool {
    state().installing.is_some()
}

/// One line saying what is missing, for places that show [`button`] next to it; None when no button applies.
pub fn short_hint(driver: &SensorDriver) -> Option<&'static str> {
    match driver {
        _ if installing() => Some("Installing the sensor driver…"),
        SensorDriver::NotInstalled => Some("No temperature from Windows."),
        SensorDriver::NeedsAdmin => Some("Needs administrator rights."),
        _ => None,
    }
}

/// The button that would make the processor temperature readable: "Enable temperature" without the driver, "Show
/// temperature" when only administrator rights are missing, a spinner while installing. Draws nothing otherwise.
pub fn button(ui: &mut Ui, driver: &SensorDriver) {
    if installing() {
        widgets::spinner(ui);
        return;
    }
    match driver {
        SensorDriver::NotInstalled => {
            if widgets::primary_button(ui, "Enable temperature").on_hover_text("Installs the PawnIO sensor driver that comes with Rigsight, after asking").clicked() {
                state().confirm = Some(confirmation());
            }
        }
        SensorDriver::NeedsAdmin => {
            if widgets::button(ui, "🛡 Show temperature").on_hover_text("Restarts Rigsight as administrator: reading the sensor driver needs it").clicked()
                && crate::util::restart_elevated()
            {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        _ => {}
    }
}

fn confirmation() -> Confirm {
    let how = if crate::util::is_elevated() {
        "Rigsight installs it now."
    } else {
        "Windows asks once for administrator permission; Rigsight then restarts as administrator and installs it."
    };
    let mut c = Confirm::new(
        TAG,
        "Enable the processor temperature?",
        format!(
            "Windows does not give programs the processor's temperature or power. Rigsight comes with PawnIO {}, a \
             signed, open-source driver by namazso that reads them from the processor.\n\n{how} Reading it needs \
             administrator rights each time Rigsight starts. PawnIO then appears in Windows' installed apps, where it \
             can be removed.",
            pawnio::INSTALLER_VERSION
        ),
        "Enable",
    );
    c.danger = false;
    c
}

/// Once per frame, from the app: starts an install asked for with `INSTALL_ARG`, shows the confirmation, and returns
/// a message for the user when something finished.
pub fn frame(ctx: &egui::Context) -> Option<(Status, String)> {
    let mut msg = None;
    let mut st = state();
    if INSTALL_ON_START.swap(false, Ordering::Relaxed) {
        if crate::util::is_elevated() {
            st.installing = Some(start(ctx));
        } else {
            msg = Some((Status::Warn, "The sensor driver was not installed: that needs administrator rights.".to_string()));
        }
    }
    if widgets::confirm_dialog(ctx, &mut st.confirm).as_deref() == Some(TAG) {
        if crate::util::is_elevated() {
            st.installing = Some(start(ctx));
        } else if restart_to_install() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            msg = Some((Status::Info, "Not enabled: Rigsight was not restarted as administrator.".to_string()));
        }
    }
    if let Some(rx) = &st.installing {
        let outcome = match rx.try_recv() {
            Ok(o) => Some(o),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
                None
            }
            Err(TryRecvError::Disconnected) => Some(InstallOutcome::Failed("the installer thread stopped".into())),
        };
        if let Some(o) = outcome {
            st.installing = None;
            if matches!(o, InstallOutcome::Installed | InstallOutcome::RestartNeeded) {
                cpusensor::retry_soon();
            }
            msg = Some(outcome_message(o, crate::util::is_elevated()));
        }
    }
    msg
}

/// Runs the installer on a worker thread (it waits for the installer to finish).
fn start(ctx: &egui::Context) -> Receiver<InstallOutcome> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        // installed in the meantime, by Rigsight or another program: nothing to run
        let outcome = if pawnio::installed_version().is_some() { InstallOutcome::Installed } else { pawnio::install() };
        let _ = tx.send(outcome);
        ctx.request_repaint();
    });
    rx
}

/// Starts Rigsight again as administrator with `INSTALL_ARG`. False when it did not start (the prompt was declined).
fn restart_to_install() -> bool {
    match std::env::current_exe() {
        Ok(exe) => crate::util::run_elevated(&exe.to_string_lossy(), INSTALL_ARG),
        Err(_) => false,
    }
}

fn outcome_message(o: InstallOutcome, elevated: bool) -> (Status, String) {
    match o {
        InstallOutcome::Installed if elevated => (Status::Ok, "Sensor driver installed: the processor temperature appears in a few seconds.".into()),
        InstallOutcome::Installed => (Status::Ok, "Sensor driver installed. Show temperature restarts Rigsight as administrator to read it.".into()),
        InstallOutcome::RestartNeeded => (Status::Warn, "Sensor driver installed; restart Windows to start it.".into()),
        InstallOutcome::Cancelled => (Status::Info, "Sensor driver not installed: cancelled.".into()),
        InstallOutcome::Failed(e) => (Status::Crit, format!("Sensor driver not installed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_only_where_a_button_helps() {
        assert!(short_hint(&SensorDriver::NotInstalled).is_some());
        assert!(short_hint(&SensorDriver::NeedsAdmin).is_some());
        assert!(short_hint(&SensorDriver::Reading).is_none());
        assert!(short_hint(&SensorDriver::NotRunning(2)).is_none());
        assert!(short_hint(&SensorDriver::Unsupported("x".into())).is_none());
    }

    #[test]
    fn messages() {
        assert_eq!(outcome_message(InstallOutcome::Installed, true).0, Status::Ok);
        assert!(outcome_message(InstallOutcome::Installed, false).1.contains("administrator"));
        assert_eq!(outcome_message(InstallOutcome::Cancelled, false).0, Status::Info);
        assert!(outcome_message(InstallOutcome::Failed("exit code 5".into()), true).1.ends_with("exit code 5"));
    }
}
