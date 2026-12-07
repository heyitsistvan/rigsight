// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Collectors: functions that read something from Windows on a worker thread and return plain data.

pub mod apps;
pub mod bench;
pub mod cleanup;
pub mod crashes;
pub mod diskbench;
pub mod drivers;
pub mod events;
pub mod evt;
pub mod netdiag;
pub mod netwifi;
pub mod power;
pub mod processes;
pub mod ramtest;
pub mod services;
pub mod smart;
pub mod space;
pub mod startup;
pub mod stress;
