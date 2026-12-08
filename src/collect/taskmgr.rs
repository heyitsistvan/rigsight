// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Figures the way Task Manager gets them, so the two can be compared: the load of each graphics adapter (its
//! busiest engine), and each process's processor share and private working set (Task Manager's "Memory" column)
//! from Windows' process table, which needs no access to the process itself.
use std::collections::HashMap;
use std::time::{Duration, Instant};


/// Entries of the process list that are not programs, which Task Manager's list of programs leaves out too: the idle
/// "process" (the time nothing ran) and Memory Compression (Windows' store of compressed memory, which Task Manager
/// counts as "Compressed" memory).
pub fn is_program(name: &str) -> bool {
    !matches!(name.trim_end_matches(".exe"), "" | "System Idle Process" | "Idle" | "Memory Compression")
}

/// One process in Windows' process table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableEntry {
    pub pid: u32,
    /// When the process started (100 ns units): with the pid it tells a process from a later one given the same pid.
    pub created: i64,
    /// Processor time used so far, user and kernel, in 100 ns units.
    pub cpu_time: u64,
    /// Private working set in bytes.
    pub private: u64,
}

/// Windows' process table (`NtQuerySystemInformation`, the call Task Manager uses). It needs no access to the
/// processes, so it covers the services, Defender and System that a program without administrator rights cannot open.
/// None when Windows refuses the call.
pub fn process_table() -> Option<Vec<TableEntry>> {
    use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
    const STATUS_INFO_LENGTH_MISMATCH: u32 = 0xC000_0004;
    // u64s keep the entries 8-byte aligned
    let mut buf: Vec<u64> = vec![0; 128 * 1024];
    for _ in 0..4 {
        let len = (buf.len() * 8) as u32;
        let mut needed = 0u32;
        let st = unsafe { NtQuerySystemInformation(SystemProcessInformation, buf.as_mut_ptr().cast(), len, &mut needed) };
        if st.0 >= 0 {
            return Some(parse_table(&buf, len as usize));
        }
        if st.0 as u32 != STATUS_INFO_LENGTH_MISMATCH {
            return None;
        }
        // processes started since the size was given: leave room for more
        buf = vec![0; (needed as usize + 64 * 1024) / 8 + 1];
    }
    None
}

fn parse_table(buf: &[u64], len: usize) -> Vec<TableEntry> {
    use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
    let base = buf.as_ptr() as *const u8;
    let size = std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>();
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + size <= len {
        let e: SYSTEM_PROCESS_INFORMATION = unsafe { std::ptr::read_unaligned(base.add(off).cast()) };
        // Reserved1 holds, in this order since Windows Vista: WorkingSetPrivateSize, HardFaultCount,
        // NumberOfThreadsHighWatermark, CycleTime, CreateTime, UserTime, KernelTime
        let at = |o: usize| i64::from_le_bytes(e.Reserved1[o..o + 8].try_into().unwrap_or([0; 8]));
        let pid = e.UniqueProcessId.0 as usize as u32;
        // pid 0 is the idle "process": the time nothing ran
        if pid != 0 {
            out.push(TableEntry {
                pid,
                created: at(24),
                cpu_time: (at(32).max(0) as u64).saturating_add(at(40).max(0) as u64),
                private: at(0).max(0) as u64,
            });
        }
        if e.NextEntryOffset == 0 {
            break;
        }
        off += e.NextEntryOffset as usize;
    }
    out
}

/// Share of the whole processor (0–100) each process used between two reads of the table `elapsed` apart. Only a
/// process present in both reads counts (same pid and start time); a new process, or a pid now used by another
/// process, has no figure until the next read.
pub fn cpu_shares(before: &[TableEntry], now: &[TableEntry], elapsed: Duration, cpus: usize) -> HashMap<u32, f32> {
    // processor time the interval offered, in 100 ns units
    let offered = elapsed.as_secs_f64() * 1e7 * cpus.max(1) as f64;
    if offered <= 0.0 {
        return HashMap::new();
    }
    let prev: HashMap<u32, &TableEntry> = before.iter().map(|e| (e.pid, e)).collect();
    now.iter()
        .filter_map(|e| {
            let p = prev.get(&e.pid).filter(|p| p.created == e.created)?;
            let used = e.cpu_time.checked_sub(p.cpu_time)? as f64;
            Some((e.pid, (used / offered * 100.0).clamp(0.0, 100.0) as f32))
        })
        .collect()
}

/// Per-process figures from one read of the process table.
#[derive(Clone, Debug, Default)]
pub struct ProcFigures {
    /// Private working set in bytes, by pid.
    pub private: HashMap<u32, u64>,
    /// Share of the whole processor since the previous read, by pid (none on the first read).
    pub cpu: HashMap<u32, f32>,
}

/// Reads the process table repeatedly, timing its own reads, so the processor shares cover exactly the time between
/// them.
pub struct ProcessTable {
    last: Option<(Instant, Vec<TableEntry>)>,
    cpus: usize,
}

impl Default for ProcessTable {
    fn default() -> Self {
        use windows::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};
        // every logical processor, across processor groups on machines with more than 64
        let cpus = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
        let cpus = if cpus > 0 { cpus } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) };
        Self { last: None, cpus }
    }
}

impl ProcessTable {
    /// None when the table cannot be read (callers then keep sysinfo's figures).
    pub fn read(&mut self) -> Option<ProcFigures> {
        let at = Instant::now();
        let now = process_table()?;
        let cpu = match &self.last {
            Some((t, before)) => cpu_shares(before, &now, at.duration_since(*t), self.cpus),
            None => HashMap::new(),
        };
        let private = now.iter().map(|e| (e.pid, e.private)).collect();
        self.last = Some((at, now));
        Some(ProcFigures { private, cpu })
    }
}

/// An adapter's LUID as counter instance names write it: `luid_0x00000000_0x00014060` is `(0x0, 0x14060)`.
pub type Luid = (u32, u32);

/// Load per adapter as Task Manager computes it: each engine's utilisation summed over the processes using it,
/// then the busiest engine. `items` are `\GPU Engine(*)\Utilization Percentage` values by instance name
/// (`pid_1234_luid_0x00000000_0x00014060_phys_0_eng_3_engtype_3D`).
pub fn busiest_engine(items: &[(String, f64)]) -> HashMap<Luid, f32> {
    let mut per_engine: HashMap<(Luid, u32, u32), f64> = HashMap::new();
    for (name, v) in items {
        if let Some(key) = engine_key(name) {
            *per_engine.entry(key).or_insert(0.0) += v.max(0.0);
        }
    }
    let mut out: HashMap<Luid, f32> = HashMap::new();
    for ((luid, _, _), v) in per_engine {
        let e = out.entry(luid).or_insert(0.0);
        *e = e.max(v.min(100.0) as f32);
    }
    out
}

/// (adapter, physical adapter, engine) from a GPU Engine instance name.
fn engine_key(name: &str) -> Option<(Luid, u32, u32)> {
    let field = |key: &str| name.split(key).nth(1).and_then(|rest| rest.split('_').next());
    let mut luid = name.split("luid_").nth(1)?.split('_');
    let high = u32::from_str_radix(luid.next()?.strip_prefix("0x")?, 16).ok()?;
    let low = u32::from_str_radix(luid.next()?.strip_prefix("0x")?, 16).ok()?;
    let phys = field("_phys_")?.parse().ok()?;
    let eng = field("_eng_")?.parse().ok()?;
    Some(((high, low), phys, eng))
}

/// Adapter names by LUID, from DXGI: the names Windows shows, the same that sysinfo reports as GPU models.
pub fn adapter_names() -> HashMap<Luid, String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let mut out = HashMap::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return out };
    for i in 0.. {
        // DXGI_ERROR_NOT_FOUND after the last adapter
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        if let Ok(d) = unsafe { adapter.GetDesc1() } {
            let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
            let name = String::from_utf16_lossy(&d.Description[..len]).trim().to_string();
            out.insert((d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart), name);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eng(pid: u32, luid: u32, e: u32, kind: &str, v: f64) -> (String, f64) {
        (format!("pid_{pid}_luid_0x00000000_0x{luid:08X}_phys_0_eng_{e}_engtype_{kind}"), v)
    }

    #[test]
    fn processes_on_one_engine_add_up() {
        let m = busiest_engine(&[eng(10, 0x14060, 0, "3D", 4.0), eng(20, 0x14060, 0, "3D", 1.5)]);
        assert_eq!(m.get(&(0, 0x14060)), Some(&5.5));
    }

    #[test]
    fn the_busiest_engine_counts_not_the_sum_of_engines() {
        // two engines of the same type stay separate, and video decode does not add to 3D
        let m = busiest_engine(&[
            eng(10, 0x14060, 0, "3D", 6.0),
            eng(10, 0x14060, 1, "3D", 2.0),
            eng(30, 0x14060, 5, "VideoDecode", 9.0),
            eng(30, 0x14060, 7, "Copy", 0.5),
        ]);
        assert_eq!(m.get(&(0, 0x14060)), Some(&9.0));
    }

    #[test]
    fn adapters_are_separate_and_capped() {
        let m = busiest_engine(&[eng(10, 0x14060, 0, "3D", 70.0), eng(20, 0x14060, 0, "3D", 60.0), eng(10, 0x15447, 0, "3D", 3.0)]);
        assert_eq!(m.get(&(0, 0x14060)), Some(&100.0));
        assert_eq!(m.get(&(0, 0x15447)), Some(&3.0));
    }

    #[test]
    fn unknown_instance_names_are_skipped() {
        assert!(busiest_engine(&[("_Total".into(), 50.0), ("pid_1_luid_zz".into(), 9.0)]).is_empty());
    }

    fn entry(pid: u32, created: i64, cpu_time: u64) -> TableEntry {
        TableEntry { pid, created, cpu_time, private: 0 }
    }

    #[test]
    fn a_process_present_in_both_reads_gets_its_share() {
        // 2 s on 4 processors offer 8 s; 2 s used is 25 %
        let m = cpu_shares(&[entry(7, 100, 10_000_000)], &[entry(7, 100, 30_000_000)], Duration::from_secs(2), 4);
        assert_eq!(m.get(&7), Some(&25.0));
    }

    #[test]
    fn new_and_reused_pids_have_no_share_yet() {
        let before = [entry(7, 100, 50_000_000)];
        let now = [entry(7, 200, 1_000), entry(8, 300, 5_000_000)];
        assert!(cpu_shares(&before, &now, Duration::from_secs(1), 4).is_empty());
    }

    #[test]
    fn shares_are_capped_and_never_negative() {
        let m = cpu_shares(&[entry(1, 1, 0), entry(2, 2, 900)], &[entry(1, 1, 99_000_000), entry(2, 2, 100)], Duration::from_secs(1), 2);
        assert_eq!(m.get(&1), Some(&100.0));
        assert_eq!(m.get(&2), None);
        assert!(cpu_shares(&[entry(1, 1, 0)], &[entry(1, 1, 5)], Duration::ZERO, 2).is_empty());
    }

    #[test]
    fn the_table_reads_this_process_as_get_process_times_does() {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let times = || {
            let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut x, &mut k, &mut u) }.expect("own times");
            let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
            (v(c) as i64, v(k) + v(u))
        };
        // other tests run in this process meanwhile, so the table's processor time lies between two readings
        let (created, cpu_before) = times();
        let table = process_table().expect("process table");
        let (_, cpu_after) = times();
        let me = table.iter().find(|e| e.pid == std::process::id()).expect("own pid listed");
        assert_eq!(me.created, created);
        assert!(me.cpu_time >= cpu_before && me.cpu_time <= cpu_after, "{} not in {cpu_before}..={cpu_after}", me.cpu_time);
        assert!(me.private > 0);
    }

    #[test]
    fn the_table_covers_processes_that_cannot_be_opened() {
        // System (pid 4) cannot be opened without administrator rights, and has always used processor time
        let table = process_table().expect("process table");
        assert!(table.iter().find(|e| e.pid == 4).is_some_and(|e| e.cpu_time > 0));
        assert!(table.len() > 20);
    }
}
