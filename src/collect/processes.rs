// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Process Monitor data: a sampling thread (every 2 s) that runs only while the page is on screen, and ending a
//! process (refused for the processes Windows needs).

use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};

#[derive(Clone, Debug, Default)]
pub struct ProcRow {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub exe: String,
    /// Share of the whole processor (0–100).
    pub cpu: f32,
    /// Private working set in bytes (Task Manager's "Memory").
    pub mem: u64,
    pub read_rate: f64,
    pub write_rate: f64,
    pub run_secs: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ProcSnapshot {
    pub rows: Vec<ProcRow>,
    pub taken: Option<Instant>,
    pub total_mem: u64,
    pub used_mem: u64,
    pub error: Option<String>,
}

/// Processes Windows cannot run without (ending them crashes or logs off the PC).
const PROTECTED: &[&str] = &[
    "system",
    "system idle process",
    "idle",
    "registry",
    "memory compression",
    "secure system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "svchost.exe",
    "dwm.exe",
    "fontdrvhost.exe",
    "sihost.exe",
    "ctfmon.exe",
    "explorer.exe",
];

pub fn is_protected(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    PROTECTED.contains(&n.as_str()) || PROTECTED.contains(&format!("{n}.exe").as_str())
}

/// Samples processes in the background while `keep_alive` keeps being called (the page is visible).
#[derive(Clone)]
pub struct Monitor {
    snap: Arc<Mutex<ProcSnapshot>>,
    seen: Arc<Mutex<Instant>>,
    running: Arc<AtomicBool>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self { snap: Arc::new(Mutex::new(ProcSnapshot::default())), seen: Arc::new(Mutex::new(Instant::now())), running: Arc::new(AtomicBool::new(false)) }
    }
}

impl Monitor {
    /// Call every frame the page is drawn: starts the sampler when it is not running.
    pub fn keep_alive(&self, ctx: &egui::Context) {
        *self.seen.lock() = Instant::now();
        if !self.running.swap(true, Ordering::AcqRel) {
            let me = self.clone();
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new().name("processes".into()).spawn(move || me.run(&ctx));
            if spawned.is_err() {
                self.running.store(false, Ordering::Release);
            }
        }
    }

    pub fn snapshot(&self) -> ProcSnapshot {
        self.snap.lock().clone()
    }

    fn run(&self, ctx: &egui::Context) {
        let mut sys = match System::new_with_specifics(RefreshKind::nothing()) {
            Ok(s) => s,
            Err(e) => {
                self.snap.lock().error = Some(format!("Process list unavailable: {e}"));
                self.running.store(false, Ordering::Release);
                return;
            }
        };
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).max(1) as f32;
        let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().with_disk_usage().with_exe(UpdateKind::OnlyIfNotSet);
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        // Processor share and memory from Windows' process table, as Task Manager: it covers the processes this program
        // cannot open (sysinfo reads 0 % for those), and "Memory" is the private working set (the full one counts
        // shared memory in every process). sysinfo's figures only when the table cannot be read.
        let mut table = crate::collect::taskmgr::ProcessTable::default();
        let _ = table.read();
        let mut last = Instant::now();
        let mut first = true;
        loop {
            // The first sample comes quickly; then every 2 s. Stop when the page has not been drawn for 3 s.
            let wait = if first { Duration::from_millis(700) } else { Duration::from_secs(2) };
            first = false;
            let t0 = Instant::now();
            while t0.elapsed() < wait {
                std::thread::sleep(Duration::from_millis(100));
            }
            if self.seen.lock().elapsed() > Duration::from_secs(3) {
                break;
            }
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
            sys.refresh_memory();
            let figures = table.read();
            let dt = last.elapsed().as_secs_f64().max(0.1);
            last = Instant::now();
            let rows: Vec<ProcRow> = sys
                .processes()
                .values()
                .filter(|p| p.pid().as_u32() != 0)
                .map(|p| {
                    let du = p.disk_usage();
                    let pid = p.pid().as_u32();
                    let (cpu, mem) = match &figures {
                        // a process seen for the first time has no share yet
                        Some(f) => (f.cpu.get(&pid).copied().unwrap_or(0.0), f.private.get(&pid).copied().unwrap_or_else(|| p.memory())),
                        None => ((p.cpu_usage() / cores).clamp(0.0, 100.0), p.memory()),
                    };
                    ProcRow {
                        pid,
                        parent: p.parent().map(|x| x.as_u32()),
                        name: p.name().to_string_lossy().to_string(),
                        exe: p.exe().map(|e| e.display().to_string()).unwrap_or_default(),
                        cpu,
                        mem,
                        read_rate: du.read_bytes as f64 / dt,
                        write_rate: du.written_bytes as f64 / dt,
                        run_secs: p.run_time(),
                    }
                })
                .collect();
            *self.snap.lock() = ProcSnapshot { rows, taken: Some(Instant::now()), total_mem: sys.total_memory(), used_mem: sys.used_memory(), error: None };
            ctx.request_repaint();
        }
        self.running.store(false, Ordering::Release);
    }
}

/// Ends a process. Refuses protected processes and this program, and checks the PID still belongs to `name`.
pub fn kill(pid: u32, name: &str) -> Result<(), String> {
    if is_protected(name) {
        return Err(format!("{name} is needed by Windows and is not ended from here."));
    }
    if pid == std::process::id() {
        return Err("That is Rigsight itself.".into());
    }
    let mut sys = System::new_with_specifics(RefreshKind::nothing()).map_err(|e| e.to_string())?;
    let current = current_name(&mut sys, pid).ok_or_else(|| "The process has already ended.".to_string())?;
    if !current.eq_ignore_ascii_case(name) {
        return Err("The process has already ended (its ID now belongs to another program).".into());
    }
    let proc = sys.process(Pid::from_u32(pid)).ok_or_else(|| "The process has already ended.".to_string())?;
    if proc.kill() { Ok(()) } else { Err("Windows refused to end it — it may need administrator rights or be protected.".into()) }
}

/// Refreshes one process and returns its current name (None when it no longer exists).
fn current_name(sys: &mut System, pid: u32) -> Option<String> {
    let p = Pid::from_u32(pid);
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[p]), true, ProcessRefreshKind::nothing());
    sys.process(p).map(|x| x.name().to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_a_live_process_by_pid() {
        // Only reads: finds this test process itself, as kill() does before ending anything.
        let mut sys = System::new_with_specifics(RefreshKind::nothing()).unwrap();
        let name = current_name(&mut sys, std::process::id()).expect("own process visible");
        assert!(name.to_lowercase().ends_with(".exe"), "{name}");
        assert_eq!(current_name(&mut sys, 0xFFFF_FFF0), None);
    }

    #[test]
    fn protected_names() {
        assert!(is_protected("csrss.exe"));
        assert!(is_protected("LSASS.EXE"));
        assert!(is_protected("System"));
        assert!(is_protected("svchost"));
        assert!(!is_protected("notepad.exe"));
    }
}
