// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (PowerAdvancedService.cs) © Paul Chirilă — unofficial Rust port.
//
//! The active power plan's settings that the Power page shows — idle timers, power button and lid, processor limits,
//! USB selective suspend, battery saver — and the sleep states the PC offers. Read-only: nothing here changes a setting,
//! and none of it needs administrator rights.

use windows::Win32::System::Power::{
    GetPwrCapabilities, GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::SystemServices::{
    GUID_DISK_POWERDOWN_TIMEOUT, GUID_DISK_SUBGROUP, GUID_ENERGY_SAVER_BATTERY_THRESHOLD, GUID_ENERGY_SAVER_BRIGHTNESS, GUID_ENERGY_SAVER_SUBGROUP, GUID_HIBERNATE_TIMEOUT,
    GUID_LIDCLOSE_ACTION, GUID_POWERBUTTON_ACTION, GUID_PROCESSOR_PERF_BOOST_MODE, GUID_PROCESSOR_SETTINGS_SUBGROUP, GUID_PROCESSOR_THROTTLE_MAXIMUM,
    GUID_PROCESSOR_THROTTLE_MINIMUM, GUID_SLEEP_SUBGROUP, GUID_STANDBY_TIMEOUT, GUID_SYSTEM_BUTTON_SUBGROUP, GUID_VIDEO_POWERDOWN_TIMEOUT, GUID_VIDEO_SUBGROUP,
};
use windows::core::GUID;

/// The windows crate has no names for these two; they are the same on every Windows PC.
const GUID_USB_SUBGROUP: GUID = GUID::from_u128(0x2a737441_1930_4402_8d77_b2bebba308a3);
const GUID_USB_SELECTIVE_SUSPEND: GUID = GUID::from_u128(0x48e6b7a6_50f5_4782_a5d4_53bb8f07e226);

/// One setting plugged in (`ac`) and on battery (`dc`); None where Windows did not return it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AcDc {
    pub ac: Option<u32>,
    pub dc: Option<u32>,
}

impl AcDc {
    pub fn get(self, on_battery: bool) -> Option<u32> {
        if on_battery { self.dc } else { self.ac }
    }
}

/// The sleep states the firmware and drivers offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepStates {
    pub s3: bool,
    pub modern_standby: bool,
    pub lid: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PlanSettings {
    /// The active scheme (compare with the Windows plans in `logic::power_rules`); None when it could not be read.
    pub scheme: Option<u128>,
    /// Seconds, 0 = never.
    pub screen_off: AcDc,
    pub sleep_after: AcDc,
    pub hibernate_after: AcDc,
    pub disk_off: AcDc,
    /// 0 nothing, 1 sleep, 2 hibernate, 3 shut down, 4 turn the screen off.
    pub power_button: AcDc,
    pub lid_close: AcDc,
    /// Minimum and maximum processor state, percent.
    pub cpu_min: AcDc,
    pub cpu_max: AcDc,
    /// 0 disabled, 1 enabled, 2 aggressive, 3 efficient enabled, 4 efficient aggressive, 5–6 the "at guaranteed" kinds.
    pub boost: AcDc,
    /// 0 off, 1 on.
    pub usb_suspend: AcDc,
    /// The battery level (percent) at which battery saver turns on by itself, 0 = never.
    pub saver_threshold: Option<u32>,
    /// Screen brightness under battery saver, percent of normal (100 = not dimmed).
    pub saver_brightness: Option<u32>,
    pub saver_on: Option<bool>,
    pub sleep: Option<SleepStates>,
}

fn active_scheme() -> Option<GUID> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    let mut p: *mut GUID = std::ptr::null_mut();
    // SAFETY: Windows allocates the GUID and hands over ownership; it is copied out and freed with LocalFree.
    unsafe {
        if PowerGetActiveScheme(None, &mut p).0 != 0 || p.is_null() {
            return None;
        }
        let g = *p;
        let _ = LocalFree(Some(HLOCAL(p as *mut _)));
        Some(g)
    }
}

/// The effective value: the user's own setting, or the plan's default when it was never changed.
fn value(scheme: &GUID, sub: &GUID, setting: &GUID, ac: bool) -> Option<u32> {
    let mut v = 0u32;
    // SAFETY: the GUID pointers are valid for the call and `v` receives the value.
    let rc = unsafe {
        if ac {
            PowerReadACValueIndex(None, Some(scheme), Some(sub), Some(setting), &mut v).0
        } else {
            PowerReadDCValueIndex(None, Some(scheme), Some(sub), Some(setting), &mut v)
        }
    };
    (rc == 0).then_some(v)
}

fn sleep_states() -> Option<SleepStates> {
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: `caps` is a properly sized structure that the call fills.
    unsafe { GetPwrCapabilities(&mut caps) }.then_some(SleepStates { s3: caps.SystemS3, modern_standby: caps.AoAc, lid: caps.LidPresent })
}

fn saver_on() -> Option<bool> {
    let mut st = SYSTEM_POWER_STATUS::default();
    // SAFETY: `st` is a properly sized structure that the call fills.
    unsafe { GetSystemPowerStatus(&mut st) }.is_ok().then_some(st.SystemStatusFlag == 1)
}

/// Reads everything; a setting Windows does not return stays None.
pub fn read() -> PlanSettings {
    let base = PlanSettings { saver_on: saver_on(), sleep: sleep_states(), ..Default::default() };
    let Some(scheme) = active_scheme() else { return base };
    let both = |sub: &GUID, setting: &GUID| AcDc { ac: value(&scheme, sub, setting, true), dc: value(&scheme, sub, setting, false) };
    PlanSettings {
        scheme: Some(scheme.to_u128()),
        screen_off: both(&GUID_VIDEO_SUBGROUP, &GUID_VIDEO_POWERDOWN_TIMEOUT),
        sleep_after: both(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT),
        hibernate_after: both(&GUID_SLEEP_SUBGROUP, &GUID_HIBERNATE_TIMEOUT),
        disk_off: both(&GUID_DISK_SUBGROUP, &GUID_DISK_POWERDOWN_TIMEOUT),
        power_button: both(&GUID_SYSTEM_BUTTON_SUBGROUP, &GUID_POWERBUTTON_ACTION),
        lid_close: both(&GUID_SYSTEM_BUTTON_SUBGROUP, &GUID_LIDCLOSE_ACTION),
        cpu_min: both(&GUID_PROCESSOR_SETTINGS_SUBGROUP, &GUID_PROCESSOR_THROTTLE_MINIMUM),
        cpu_max: both(&GUID_PROCESSOR_SETTINGS_SUBGROUP, &GUID_PROCESSOR_THROTTLE_MAXIMUM),
        boost: both(&GUID_PROCESSOR_SETTINGS_SUBGROUP, &GUID_PROCESSOR_PERF_BOOST_MODE),
        usb_suspend: both(&GUID_USB_SUBGROUP, &GUID_USB_SELECTIVE_SUSPEND),
        // battery saver only works on battery, so only its battery value means anything
        saver_threshold: value(&scheme, &GUID_ENERGY_SAVER_SUBGROUP, &GUID_ENERGY_SAVER_BATTERY_THRESHOLD, false),
        saver_brightness: value(&scheme, &GUID_ENERGY_SAVER_SUBGROUP, &GUID_ENERGY_SAVER_BRIGHTNESS, false),
        ..base
    }
}
