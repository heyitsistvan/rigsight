// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! WMI helpers. Rows are converted to plain Rust values on the calling (worker) thread so they can be sent anywhere.
//! Never call these from the UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use wmi::{Variant, WMIConnection};

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub enum WVal {
    Null,
    Str(String),
    I(i64),
    U(u64),
    F(f64),
    B(bool),
    Arr(Vec<WVal>),
}

impl WVal {
    fn from_variant(v: Variant) -> WVal {
        match v {
            Variant::Empty | Variant::Null | Variant::Unknown(_) | Variant::Object(_) => WVal::Null,
            Variant::String(s) => WVal::Str(s),
            Variant::I1(x) => WVal::I(x as i64),
            Variant::I2(x) => WVal::I(x as i64),
            Variant::I4(x) => WVal::I(x as i64),
            Variant::I8(x) => WVal::I(x),
            Variant::R4(x) => WVal::F(x as f64),
            Variant::R8(x) => WVal::F(x),
            Variant::Bool(b) => WVal::B(b),
            Variant::UI1(x) => WVal::U(x as u64),
            Variant::UI2(x) => WVal::U(x as u64),
            Variant::UI4(x) => WVal::U(x as u64),
            Variant::UI8(x) => WVal::U(x),
            Variant::Array(a) => WVal::Arr(a.into_iter().map(WVal::from_variant).collect()),
        }
    }

    pub fn as_str(&self) -> String {
        match self {
            WVal::Str(s) => s.trim().to_string(),
            WVal::I(x) => x.to_string(),
            WVal::U(x) => x.to_string(),
            WVal::F(x) => x.to_string(),
            WVal::B(b) => b.to_string(),
            WVal::Arr(a) => a.iter().map(|v| v.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
            WVal::Null => String::new(),
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            WVal::U(x) => Some(*x),
            WVal::I(x) if *x >= 0 => Some(*x as u64),
            WVal::F(x) if *x >= 0.0 => Some(*x as u64),
            WVal::Str(s) => s.trim().parse().ok(),
            WVal::B(b) => Some(*b as u64),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            WVal::U(x) => Some(*x as i64),
            WVal::I(x) => Some(*x),
            WVal::F(x) => Some(*x as i64),
            WVal::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            WVal::U(x) => Some(*x as f64),
            WVal::I(x) => Some(*x as f64),
            WVal::F(x) => Some(*x),
            WVal::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            WVal::B(b) => Some(*b),
            WVal::U(x) => Some(*x != 0),
            WVal::I(x) => Some(*x != 0),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> &[WVal] {
        match self {
            WVal::Arr(a) => a,
            _ => &[],
        }
    }

    /// WMI arrays of UTF-16 code units (e.g. WmiMonitorID.UserFriendlyName) → text.
    pub fn as_u16_text(&self) -> String {
        let units: Vec<u16> = self.as_arr().iter().filter_map(|v| v.as_u64()).map(|x| x as u16).take_while(|&c| c != 0).collect();
        String::from_utf16_lossy(&units).trim().to_string()
    }
}

pub type Row = HashMap<String, WVal>;

pub trait RowExt {
    fn s(&self, k: &str) -> String;
    fn u(&self, k: &str) -> Option<u64>;
    fn i(&self, k: &str) -> Option<i64>;
    fn f(&self, k: &str) -> Option<f64>;
    fn b(&self, k: &str) -> Option<bool>;
    fn arr(&self, k: &str) -> Vec<WVal>;
}

impl RowExt for Row {
    fn s(&self, k: &str) -> String {
        self.get(k).map(|v| v.as_str()).unwrap_or_default()
    }
    fn u(&self, k: &str) -> Option<u64> {
        self.get(k).and_then(|v| v.as_u64())
    }
    fn i(&self, k: &str) -> Option<i64> {
        self.get(k).and_then(|v| v.as_i64())
    }
    fn f(&self, k: &str) -> Option<f64> {
        self.get(k).and_then(|v| v.as_f64())
    }
    fn b(&self, k: &str) -> Option<bool> {
        self.get(k).and_then(|v| v.as_bool())
    }
    fn arr(&self, k: &str) -> Vec<WVal> {
        self.get(k).map(|v| v.as_arr().to_vec()).unwrap_or_default()
    }
}

thread_local! {
    static CONNS: RefCell<HashMap<String, WMIConnection>> = RefCell::new(HashMap::new());
}

/// Runs a WQL query in a namespace (e.g. `ROOT\CIMV2`, `ROOT\WMI`). Connections are cached per thread.
pub fn query_ns(namespace: &str, wql: &str) -> Result<Vec<Row>, String> {
    CONNS.with(|c| {
        let mut map = c.borrow_mut();
        let key = namespace.to_ascii_uppercase();
        if !map.contains_key(&key) {
            let con = WMIConnection::with_namespace_path(namespace).map_err(|e| format!("WMI {namespace}: {e}"))?;
            map.insert(key.clone(), con);
        }
        let con = map.get(&key).expect("connection inserted above");
        let raw: Vec<HashMap<String, Variant>> = con.raw_query(wql).map_err(|e| format!("WMI query failed ({wql}): {e}"))?;
        Ok(raw.into_iter().map(|r| r.into_iter().map(|(k, v)| (k, WVal::from_variant(v))).collect()).collect())
    })
}

/// Query in ROOT\CIMV2.
pub fn query(wql: &str) -> Result<Vec<Row>, String> {
    query_ns(r"ROOT\CIMV2", wql)
}

/// Query returning an empty list on failure (for optional data).
pub fn query_or_empty(ns: &str, wql: &str) -> Vec<Row> {
    query_ns(ns, wql).unwrap_or_default()
}

/// Drops this thread's cached connections (e.g. after a namespace disappeared).
pub fn reset_thread_connections() {
    CONNS.with(|c| c.borrow_mut().clear());
}
