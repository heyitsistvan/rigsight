// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Collectors: functions that read something from Windows on a worker thread and return plain data.

pub mod appinsight;
pub mod apps;
pub mod bench;
pub mod cleanup;
pub mod cpusensor;
pub mod crashes;
pub mod diskbench;
pub mod drivers;
pub mod events;
pub mod evt;
pub mod fps;
pub mod gpusensor;
pub mod memstat;
pub mod netdiag;
pub mod netwifi;
pub mod pawnio;
pub mod plan_settings;
pub mod power;
pub mod processes;
pub mod ramtest;
pub mod service_facts;
pub mod services;
pub mod smart;
pub mod space;
pub mod startup;
pub mod stress;
pub mod sysfacts;
pub mod taskmgr;
pub mod trim;
