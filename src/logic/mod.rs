// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Pure diagnostic rules (no UI, no I/O), each with tests ported from the original where it had them.

pub mod battery;
pub mod bench_score;
pub mod bsod;
pub mod device_sketch;
pub mod health;
pub mod power_rules;
pub mod smart;
pub mod throttle;
