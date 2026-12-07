// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (Wi-Fi tab) © Paul Chirilă — unofficial Rust port.
//
//! Wi-Fi through the WLAN API: the current connection and the nearby networks from the adapter's last scan.
//! Read-only — it never starts a scan or changes a connection.

use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::core::GUID;

#[derive(Clone, Debug, Default)]
pub struct WifiConn {
    pub ssid: String,
    pub profile: String,
    pub bssid: String,
    pub signal_pct: u32,
    pub rssi: Option<i32>,
    pub channel: Option<u32>,
    pub band: Option<&'static str>,
    pub rx_mbps: f64,
    pub tx_mbps: f64,
    pub phy: &'static str,
    pub auth: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct WifiNet {
    pub ssid: String,
    pub signal_pct: u32,
    pub rssi: Option<i32>,
    pub channel: Option<u32>,
    pub band: Option<&'static str>,
    pub secured: bool,
    pub auth: &'static str,
    pub connected: bool,
    pub has_profile: bool,
    pub bssids: u32,
}

#[derive(Clone, Debug)]
pub enum WifiState {
    /// No WLAN service, or no wireless adapter.
    NoAdapter(String),
    /// The adapter exists but its radio is switched off.
    Off { adapter: String },
    Ready { adapter: String, state: &'static str, current: Option<WifiConn>, networks: Vec<WifiNet> },
}

/// Channel and band from a centre frequency in kHz.
pub fn freq_to_channel(khz: u32) -> Option<(u32, &'static str)> {
    let mhz = khz / 1000;
    match mhz {
        2484 => Some((14, "2.4 GHz")),
        2412..=2472 if (mhz - 2407) % 5 == 0 => Some(((mhz - 2407) / 5, "2.4 GHz")),
        5935 => Some((2, "6 GHz")),
        5955..=7115 if (mhz - 5950) % 5 == 0 => Some(((mhz - 5950) / 5, "6 GHz")),
        5150..=5925 if (mhz - 5000) % 5 == 0 => Some(((mhz - 5000) / 5, "5 GHz")),
        _ => None,
    }
}

pub fn phy_name(p: DOT11_PHY_TYPE) -> &'static str {
    match p.0 {
        4 => "802.11a",
        5 => "802.11b",
        6 => "802.11g",
        7 => "Wi-Fi 4 (802.11n)",
        8 => "Wi-Fi 5 (802.11ac)",
        10 => "Wi-Fi 6 (802.11ax)",
        11 => "Wi-Fi 7 (802.11be)",
        _ => "—",
    }
}

pub fn auth_name(a: DOT11_AUTH_ALGORITHM) -> &'static str {
    match a.0 {
        1 => "Open",
        2 => "Shared key",
        3 => "WPA-Enterprise",
        4 => "WPA-Personal",
        5 => "WPA-None",
        6 => "WPA2-Enterprise",
        7 => "WPA2-Personal",
        8 => "WPA3-Enterprise",
        9 => "WPA3-Personal",
        10 => "OWE",
        11 => "WPA3-Enterprise",
        _ => "—",
    }
}

fn ssid_text(s: &DOT11_SSID) -> String {
    let n = (s.uSSIDLength as usize).min(32);
    String::from_utf8_lossy(&s.ucSSID[..n]).into_owned()
}

fn wide_text(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

fn state_name(s: WLAN_INTERFACE_STATE) -> &'static str {
    match s.0 {
        0 => "Not ready",
        1 => "Connected",
        2 => "Ad-hoc",
        3 => "Disconnecting",
        4 => "Disconnected",
        5 => "Associating",
        6 => "Discovering",
        7 => "Authenticating",
        _ => "—",
    }
}

struct Client(HANDLE);

impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.0, None);
        }
    }
}

/// Owns memory returned by the WLAN API.
struct WlanMem<T>(*mut T);

impl<T> Drop for WlanMem<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WlanFreeMemory(self.0 as *const _) };
        }
    }
}

struct Bss {
    ssid: String,
    bssid: [u8; 6],
    rssi: i32,
    freq_khz: u32,
}

fn bss_list(h: HANDLE, guid: &GUID) -> Vec<Bss> {
    let mut p: *mut WLAN_BSS_LIST = std::ptr::null_mut();
    let rc = unsafe { WlanGetNetworkBssList(h, guid, None, dot11_BSS_type_any, false, None, &mut p) };
    let mem = WlanMem(p);
    if rc != 0 || mem.0.is_null() {
        return Vec::new();
    }
    unsafe {
        let list = &*mem.0;
        let items = std::slice::from_raw_parts(list.wlanBssEntries.as_ptr(), list.dwNumberOfItems as usize);
        items.iter().map(|b| Bss { ssid: ssid_text(&b.dot11Ssid), bssid: b.dot11Bssid, rssi: b.lRssi, freq_khz: b.ulChCenterFrequency }).collect()
    }
}

fn radio_off(h: HANDLE, guid: &GUID) -> bool {
    let mut size = 0u32;
    let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
    let rc = unsafe { WlanQueryInterface(h, guid, wlan_intf_opcode_radio_state, None, &mut size, &mut p, None) };
    let mem = WlanMem(p);
    if rc != 0 || mem.0.is_null() || (size as usize) < std::mem::size_of::<u32>() {
        return false;
    }
    unsafe {
        let rs = &*(mem.0 as *const WLAN_RADIO_STATE);
        let n = (rs.dwNumberOfPhys as usize).min(64);
        n > 0 && rs.PhyRadioState[..n].iter().all(|ph| ph.dot11SoftwareRadioState == dot11_radio_state_off || ph.dot11HardwareRadioState == dot11_radio_state_off)
    }
}

fn mac_text(b: &[u8; 6]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(":")
}

/// Reads the Wi-Fi state. Safe to call on page open (local API only).
pub fn query() -> WifiState {
    let mut h = HANDLE::default();
    let mut ver = 0u32;
    let rc = unsafe { WlanOpenHandle(2, None, &mut ver, &mut h) };
    if rc != 0 {
        return WifiState::NoAdapter(if rc == 1062 { "The WLAN AutoConfig service is not running.".into() } else { "No Wi-Fi adapter was found.".into() });
    }
    let client = Client(h);

    let mut ifs: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    let rc = unsafe { WlanEnumInterfaces(client.0, None, &mut ifs) };
    let ifs = WlanMem(ifs);
    if rc != 0 || ifs.0.is_null() {
        return WifiState::NoAdapter("No Wi-Fi adapter was found.".into());
    }
    let infos: Vec<(GUID, String, WLAN_INTERFACE_STATE)> = unsafe {
        let list = &*ifs.0;
        std::slice::from_raw_parts(list.InterfaceInfo.as_ptr(), list.dwNumberOfItems as usize)
            .iter()
            .map(|i| (i.InterfaceGuid, wide_text(&i.strInterfaceDescription), i.isState))
            .collect()
    };
    drop(ifs);
    // prefer a connected interface
    let Some((guid, adapter, istate)) = infos.iter().find(|i| i.2 == wlan_interface_state_connected).or(infos.first()).cloned() else {
        return WifiState::NoAdapter("No Wi-Fi adapter was found.".into());
    };

    if radio_off(client.0, &guid) {
        return WifiState::Off { adapter };
    }

    let bss = bss_list(client.0, &guid);

    let current = if istate == wlan_interface_state_connected {
        let mut size = 0u32;
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        let rc = unsafe { WlanQueryInterface(client.0, &guid, wlan_intf_opcode_current_connection, None, &mut size, &mut p, None) };
        let mem = WlanMem(p);
        if rc == 0 && !mem.0.is_null() && size as usize >= std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
            let ca = unsafe { &*(mem.0 as *const WLAN_CONNECTION_ATTRIBUTES) };
            let assoc = &ca.wlanAssociationAttributes;
            let me = bss.iter().find(|b| b.bssid == assoc.dot11Bssid);
            let ch = me.and_then(|b| freq_to_channel(b.freq_khz));
            Some(WifiConn {
                ssid: ssid_text(&assoc.dot11Ssid),
                profile: wide_text(&ca.strProfileName),
                bssid: mac_text(&assoc.dot11Bssid),
                signal_pct: assoc.wlanSignalQuality,
                rssi: me.map(|b| b.rssi),
                channel: ch.map(|c| c.0),
                band: ch.map(|c| c.1),
                rx_mbps: assoc.ulRxRate as f64 / 1000.0,
                tx_mbps: assoc.ulTxRate as f64 / 1000.0,
                phy: phy_name(assoc.dot11PhyType),
                auth: auth_name(ca.wlanSecurityAttributes.dot11AuthAlgorithm),
            })
        } else {
            None
        }
    } else {
        None
    };

    // nearby networks (from the adapter's last scan), one row per SSID
    let mut networks: Vec<WifiNet> = Vec::new();
    let mut p: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
    let rc = unsafe { WlanGetAvailableNetworkList(client.0, &guid, 0, None, &mut p) };
    let mem = WlanMem(p);
    if rc == 0 && !mem.0.is_null() {
        let items = unsafe {
            let list = &*mem.0;
            std::slice::from_raw_parts(list.Network.as_ptr(), list.dwNumberOfItems as usize)
        };
        for n in items {
            let ssid = ssid_text(&n.dot11Ssid);
            let best = bss.iter().filter(|b| !ssid.is_empty() && b.ssid == ssid).max_by_key(|b| b.rssi);
            let ch = best.and_then(|b| freq_to_channel(b.freq_khz));
            let net = WifiNet {
                ssid: ssid.clone(),
                signal_pct: n.wlanSignalQuality,
                rssi: best.map(|b| b.rssi),
                channel: ch.map(|c| c.0),
                band: ch.map(|c| c.1),
                secured: n.bSecurityEnabled.as_bool(),
                auth: auth_name(n.dot11DefaultAuthAlgorithm),
                connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
                has_profile: n.dwFlags & 2 != 0,
                bssids: n.uNumberOfBssids,
            };
            match networks.iter_mut().find(|x| !ssid.is_empty() && x.ssid == ssid) {
                Some(x) => {
                    x.connected |= net.connected;
                    x.has_profile |= net.has_profile;
                    if net.signal_pct > x.signal_pct {
                        x.signal_pct = net.signal_pct;
                    }
                }
                None => networks.push(net),
            }
        }
    }
    drop(mem);
    networks.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal_pct.cmp(&a.signal_pct)));

    WifiState::Ready { adapter, state: state_name(istate), current, networks }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels() {
        assert_eq!(freq_to_channel(2_412_000), Some((1, "2.4 GHz")));
        assert_eq!(freq_to_channel(2_437_000), Some((6, "2.4 GHz")));
        assert_eq!(freq_to_channel(2_484_000), Some((14, "2.4 GHz")));
        assert_eq!(freq_to_channel(5_180_000), Some((36, "5 GHz")));
        assert_eq!(freq_to_channel(5_745_000), Some((149, "5 GHz")));
        assert_eq!(freq_to_channel(5_955_000), Some((1, "6 GHz")));
        assert_eq!(freq_to_channel(6_115_000), Some((33, "6 GHz")));
        assert_eq!(freq_to_channel(0), None);
    }

    #[test]
    fn names() {
        assert_eq!(phy_name(dot11_phy_type_he), "Wi-Fi 6 (802.11ax)");
        assert_eq!(auth_name(DOT11_AUTH_ALGO_RSNA_PSK), "WPA2-Personal");
    }
}
