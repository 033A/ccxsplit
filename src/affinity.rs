use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io;
use std::mem;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::topology::expand_cpu_list;

/// `ioprio_get` / `ioprio_set` selector targeting a single process/thread (`IOPRIO_WHO_PROCESS`).
const IOPRIO_WHO_PROCESS: libc::c_int = 1;
/// Bit shift for the I/O scheduling class in a Linux ioprio value (`IOPRIO_CLASS_SHIFT`).
const IOPRIO_CLASS_SHIFT: libc::c_int = 13;
/// Linux idle I/O scheduling class (`IOPRIO_CLASS_IDLE`).
///
/// Applies on I/O schedulers that support I/O priorities (e.g., BFQ, or
/// mq-deadline where enabled). Unsupported kernels/schedulers return errors
/// such as `EINVAL` or `ENOSYS`, which are ignored gracefully.
const IOPRIO_CLASS_IDLE: libc::c_int = 3;
/// Encoded idle I/O priority value passed to `SYS_ioprio_set`.
const IOPRIO_IDLE_VALUE: libc::c_int = IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT;
/// Lowered scheduling niceness applied to background worker threads when throttling is enabled.
const BG_NICE_LEVEL: libc::c_int = 15;
/// Polling interval for [`BgWatcher`].
const BG_WATCH_INTERVAL: Duration = Duration::from_secs(3);
/// Sleep granularity used by [`BgWatcher`] so shutdown stays responsive.
const BG_WATCH_SLEEP_STEP: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub(crate) struct ProcEntry {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    pub(crate) name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TidSavedState {
    cpus: Vec<u32>,
    nice: Option<libc::c_int>,
    ioprio: Option<libc::c_int>,
    throttled: bool,
}

/// Snapshot of original per-TID scheduling state captured before `ccxsplit` modifies threads.
///
/// First-write-wins semantics ensure repeated [`BgWatcher`] polls never overwrite a thread's
/// original affinity, niceness, or I/O priority. Calling [`SavedState::restore`] drains the
/// recorded entries, making restoration idempotent.
#[derive(Debug, Default)]
pub(crate) struct SavedState {
    entries: HashMap<u32, TidSavedState>,
}

impl SavedState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn contains(&self, tid: u32) -> bool {
        self.entries.contains_key(&tid)
    }

    fn is_throttled(&self, tid: u32) -> bool {
        self.entries.get(&tid).is_some_and(|entry| entry.throttled)
    }

    /// Inserts `state` only if `tid` has not already been recorded (first-write-wins).
    /// Returns `true` if the entry was newly inserted.
    fn record_if_absent(&mut self, tid: u32, state: TidSavedState) -> bool {
        match self.entries.entry(tid) {
            Entry::Vacant(slot) => {
                slot.insert(state);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    fn mark_throttled(&mut self, tid: u32) {
        if let Some(entry) = self.entries.get_mut(&tid) {
            entry.throttled = true;
        }
    }

    fn drain_entries(&mut self) -> Vec<(u32, TidSavedState)> {
        self.entries.drain().collect()
    }

    fn prune_with<F>(&mut self, mut is_alive: F) -> usize
    where
        F: FnMut(u32) -> bool,
    {
        let before = self.entries.len();
        self.entries.retain(|&tid, _| is_alive(tid));
        before - self.entries.len()
    }

    fn prune_exited_tids(&mut self) -> usize {
        self.prune_with(|tid| Path::new(&format!("/proc/{tid}")).exists())
    }

    /// Restores every recorded TID to its saved CPU affinity, niceness, and I/O priority.
    ///
    /// Ignores `ESRCH` (thread exited) and `EPERM` (insufficient privileges to lower nice or
    /// reset ioprio). Drains recorded entries so repeated calls are idempotent.
    pub(crate) fn restore(&mut self) -> usize {
        let mut restored = 0;
        for (tid, entry) in self.drain_entries() {
            if let Some(cpu_set) = build_cpu_set_from_cpus(&entry.cpus)
                && set_tid_affinity(tid, &cpu_set).is_ok()
            {
                restored += 1;
            }
            if entry.throttled {
                if let Some(nice) = entry.nice {
                    set_tid_nice(tid, nice);
                }
                set_tid_ioprio(tid, entry.ioprio.unwrap_or(0));
            }
        }
        restored
    }
}

/// Stoppable background watcher that pins and optionally throttles newly spawned matching
/// processes and worker threads every 3 seconds.
pub(crate) struct BgWatcher {
    stop_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl BgWatcher {
    /// Spawns a watcher thread sharing `saved` and `stop_flag` with the caller (and optional
    /// signal handler).
    pub(crate) fn start(
        apps: Vec<String>,
        cpus: String,
        throttle_bg: bool,
        saved: Arc<Mutex<SavedState>>,
        stop_flag: Arc<AtomicBool>,
    ) -> Self {
        let cpu_list = expand_cpu_list(&cpus);
        if build_cpu_set_from_cpus(&cpu_list).is_none() || apps.is_empty() {
            return Self {
                stop_flag,
                handle: None,
            };
        }

        let thread_stop = Arc::clone(&stop_flag);
        let handle = thread::spawn(move || {
            let Some(cpu_set) = build_cpu_set_from_cpus(&cpu_list) else {
                return;
            };
            let mut elapsed = Duration::ZERO;
            while !thread_stop.load(Ordering::Acquire) {
                thread::sleep(BG_WATCH_SLEEP_STEP);
                elapsed = elapsed.saturating_add(BG_WATCH_SLEEP_STEP);
                if elapsed < BG_WATCH_INTERVAL || thread_stop.load(Ordering::Acquire) {
                    continue;
                }
                elapsed = Duration::ZERO;
                if let Ok(mut state) = saved.lock() {
                    let _ = state.prune_exited_tids();
                    let _ = apply_affinity_inner(&apps, &cpu_set, throttle_bg, Some(&mut state));
                }
            }
        });

        Self {
            stop_flag,
            handle: Some(handle),
        }
    }

    pub(crate) fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BgWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn parse_proc_status(pid: u32, content: &str) -> Option<ProcEntry> {
    let mut name = None;
    let mut ppid = 0u32;

    for line in content.lines() {
        if let Some(val) = line.strip_prefix("Name:") {
            name = Some(val.trim().to_string());
        } else if let Some(val) = line.strip_prefix("PPid:") {
            ppid = val.trim().parse::<u32>().unwrap_or(0);
        }
    }

    Some(ProcEntry {
        pid,
        ppid,
        name: name?,
    })
}

pub(crate) fn snapshot_processes() -> Vec<ProcEntry> {
    let mut procs = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return procs;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        let status_path = entry.path().join("status");
        if let Ok(content) = fs::read_to_string(status_path)
            && let Some(proc_entry) = parse_proc_status(pid, &content)
        {
            procs.push(proc_entry);
        }
    }
    procs
}

pub(crate) fn collect_matching_tree_pids(
    procs: &[ProcEntry],
    patterns: &[String],
    self_pid: u32,
) -> Vec<u32> {
    let lower_patterns: Vec<String> = patterns
        .iter()
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();

    if lower_patterns.is_empty() {
        return Vec::new();
    }

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();

    for p in procs {
        children.entry(p.ppid).or_default().push(p.pid);
        let lower_name = p.name.to_lowercase();
        if lower_patterns.iter().any(|pat| lower_name.contains(pat))
            && p.pid != self_pid
            && visited.insert(p.pid)
        {
            queue.push_back(p.pid);
        }
    }

    while let Some(pid) = queue.pop_front() {
        if let Some(kids) = children.get(&pid) {
            for &kid in kids {
                if kid != self_pid && visited.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
    }

    visited.into_iter().collect()
}

fn cpu_list_to_cpu_set(cpus: &[u32]) -> (libc::cpu_set_t, usize) {
    let max_cpu = libc::CPU_SETSIZE as u32;
    // SAFETY: `libc::cpu_set_t` is a plain integer-array bitset for which the all-zero bit pattern
    // is a valid value.
    let mut set: libc::cpu_set_t = unsafe { mem::zeroed() };
    // SAFETY: `set` is a valid stack-local `libc::cpu_set_t`.
    unsafe { libc::CPU_ZERO(&mut set) };

    let mut added = 0;
    for &cpu in cpus {
        if cpu >= max_cpu {
            continue;
        }
        // SAFETY: `cpu < libc::CPU_SETSIZE as u32`, so `cpu as usize` is in bounds for `set`.
        unsafe { libc::CPU_SET(cpu as usize, &mut set) };
        added += 1;
    }
    (set, added)
}

fn build_cpu_set_from_cpus(cpus: &[u32]) -> Option<libc::cpu_set_t> {
    let (set, added) = cpu_list_to_cpu_set(cpus);
    (added > 0).then_some(set)
}

fn cpu_set_to_cpu_list(set: &libc::cpu_set_t) -> Vec<u32> {
    let max_cpu = libc::CPU_SETSIZE as usize;
    let mut cpus = Vec::new();
    for cpu in 0..max_cpu {
        // SAFETY: `cpu < libc::CPU_SETSIZE as usize`, so `cpu` is in bounds for `set`.
        let is_set = unsafe { libc::CPU_ISSET(cpu, set) };
        if is_set {
            cpus.push(cpu as u32);
        }
    }
    cpus
}

fn read_pid_tids(pid: u32) -> Vec<u32> {
    let task_dir = format!("/proc/{pid}/task");
    let Ok(entries) = fs::read_dir(task_dir) else {
        return vec![pid];
    };

    let mut tids = Vec::new();
    for entry in entries.flatten() {
        if let Ok(tid) = entry.file_name().to_string_lossy().parse::<u32>() {
            tids.push(tid);
        }
    }

    if tids.is_empty() { vec![pid] } else { tids }
}

fn get_tid_affinity(tid: u32) -> Option<Vec<u32>> {
    // SAFETY: `libc::cpu_set_t` is a plain integer-array bitset for which the all-zero bit pattern
    // is a valid value.
    let mut set: libc::cpu_set_t = unsafe { mem::zeroed() };
    // SAFETY: `set` is a valid stack-local `libc::cpu_set_t`.
    unsafe { libc::CPU_ZERO(&mut set) };

    // SAFETY: `set` has exact size `size_of::<libc::cpu_set_t>()` and is writable.
    let rc = unsafe {
        libc::sched_getaffinity(
            tid as libc::pid_t,
            mem::size_of::<libc::cpu_set_t>(),
            &mut set,
        )
    };
    if rc == 0 {
        return Some(cpu_set_to_cpu_list(&set));
    }

    // Handle race exits (`ESRCH`) and unreadable threads without panicking or noisy errors.
    let _err = io::Error::last_os_error();
    None
}

fn set_tid_affinity(tid: u32, set: &libc::cpu_set_t) -> Result<(), io::Error> {
    // SAFETY: `set` is a valid `libc::cpu_set_t` of exact size `size_of::<libc::cpu_set_t>()`.
    let rc = unsafe {
        libc::sched_setaffinity(tid as libc::pid_t, mem::size_of::<libc::cpu_set_t>(), set)
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn get_tid_nice(tid: u32) -> Option<libc::c_int> {
    // SAFETY: `libc::__errno_location()` returns the calling thread's writable errno slot.
    // Clearing errno before `getpriority` is required because `-1` is both a valid nice value
    // and the error sentinel.
    unsafe {
        *libc::__errno_location() = 0;
    }
    // SAFETY: `getpriority` takes a process/thread ID and does not retain pointers.
    let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, tid) };
    if io::Error::last_os_error().raw_os_error() == Some(0) {
        Some(nice)
    } else {
        None
    }
}

fn set_tid_nice(tid: u32, nice: libc::c_int) -> bool {
    // SAFETY: `setpriority` takes plain scalar arguments.
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) };
    if rc == 0 {
        true
    } else {
        // Ignore `ESRCH` (thread exited) and `EPERM` (e.g. non-root lowering nice back).
        let _err = io::Error::last_os_error();
        false
    }
}

fn get_tid_ioprio(tid: u32) -> Option<libc::c_int> {
    // SAFETY: `SYS_ioprio_get` takes `(which, who)` scalar integers and returns the encoded
    // ioprio value (>= 0) or `-1` on error; args are passed as `c_long` to match the variadic
    // `long` ABI.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_ioprio_get,
            IOPRIO_WHO_PROCESS as libc::c_long,
            tid as libc::c_long,
        )
    };
    if ret >= 0 {
        Some(ret as libc::c_int)
    } else {
        None
    }
}

fn set_tid_ioprio(tid: u32, ioprio: libc::c_int) -> bool {
    // SAFETY: `SYS_ioprio_set` takes `(which, who, ioprio)` scalar integers; args are passed as
    // `c_long` to match the variadic `long` ABI.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS as libc::c_long,
            tid as libc::c_long,
            ioprio as libc::c_long,
        )
    };
    if rc == 0 {
        true
    } else {
        // Ignore `EPERM`, `ESRCH`, `EINVAL`, and `ENOSYS` (unsupported scheduler/kernel).
        let _err = io::Error::last_os_error();
        false
    }
}

fn ioprio_class(ioprio: libc::c_int) -> libc::c_int {
    (ioprio >> IOPRIO_CLASS_SHIFT) & 0x7
}

fn priority_reset_needed(nice: Option<libc::c_int>, ioprio: Option<libc::c_int>) -> (bool, bool) {
    let reset_nice = nice.is_some_and(|n| n >= BG_NICE_LEVEL);
    let reset_ioprio = ioprio.is_some_and(|io| ioprio_class(io) == IOPRIO_CLASS_IDLE);
    (reset_nice, reset_ioprio)
}

fn snapshot_tid_state(tid: u32) -> Option<TidSavedState> {
    let cpus = get_tid_affinity(tid)?;
    let nice = get_tid_nice(tid);
    let ioprio = get_tid_ioprio(tid);
    Some(TidSavedState {
        cpus,
        nice,
        ioprio,
        throttled: false,
    })
}

fn apply_affinity_inner(
    apps: &[String],
    cpu_set: &libc::cpu_set_t,
    throttle_bg: bool,
    mut saved: Option<&mut SavedState>,
) -> (usize, usize) {
    let procs = snapshot_processes();
    let targets = collect_matching_tree_pids(&procs, apps, std::process::id());
    if targets.is_empty() {
        return (0, 0);
    }

    let mut updated_procs = 0;
    for pid in &targets {
        let mut proc_updated = false;
        for tid in read_pid_tids(*pid) {
            let already_saved = saved.as_deref().is_some_and(|state| state.contains(tid));
            let already_throttled = saved
                .as_deref()
                .is_some_and(|state| state.is_throttled(tid));
            if already_saved && (!throttle_bg || already_throttled) {
                proc_updated = true;
                continue;
            }

            let pending_snapshot = if saved.is_some() && !already_saved {
                let Some(snap) = snapshot_tid_state(tid) else {
                    continue;
                };
                Some(snap)
            } else {
                None
            };

            match set_tid_affinity(tid, cpu_set) {
                Ok(()) => {
                    proc_updated = true;
                    if let Some(state) = saved.as_deref_mut()
                        && let Some(snap) = pending_snapshot
                    {
                        state.record_if_absent(tid, snap);
                    }
                    if throttle_bg {
                        set_tid_nice(tid, BG_NICE_LEVEL);
                        set_tid_ioprio(tid, IOPRIO_IDLE_VALUE);
                        if let Some(state) = saved.as_deref_mut() {
                            state.mark_throttled(tid);
                        }
                    }
                }
                Err(_) => {
                    // Thread may have exited (`ESRCH`) or cannot be repinned (`EPERM`).
                }
            }
        }
        if proc_updated {
            updated_procs += 1;
        }
    }

    (updated_procs, targets.len())
}

/// Applies CPU affinity (and optional background nice/I/O throttling) to matching processes and
/// their threads while recording original per-TID state in `saved` for later restoration.
pub(crate) fn apply_affinity_with_state(
    apps: &[String],
    cpus: &str,
    throttle_bg: bool,
    saved: &mut SavedState,
) -> usize {
    let cpu_list = expand_cpu_list(cpus);
    let Some(cpu_set) = build_cpu_set_from_cpus(&cpu_list) else {
        return 0;
    };
    let (updated, _) = apply_affinity_inner(apps, &cpu_set, throttle_bg, Some(saved));
    updated
}

pub(crate) fn apply_affinity(apps: &[String], cpus: &str, throttle_bg: bool) {
    let cpu_list = expand_cpu_list(cpus);
    let Some(cpu_set) = build_cpu_set_from_cpus(&cpu_list) else {
        eprintln!("No valid CPUs found in affinity mask '{cpus}'.");
        return;
    };

    let (updated, total) = apply_affinity_inner(apps, &cpu_set, throttle_bg, None);
    if total == 0 {
        println!("No running processes matched: {}", apps.join(", "));
        return;
    }
    println!(
        "Updated {updated}/{total} matching process(es) (including child workers) to CPUs {cpus}."
    );
}

pub(crate) fn restore_affinity(apps: &[String], cpus: &str) {
    let cpu_list = expand_cpu_list(cpus);
    let Some(cpu_set) = build_cpu_set_from_cpus(&cpu_list) else {
        eprintln!("No valid CPUs found in affinity mask '{cpus}'.");
        return;
    };

    let procs = snapshot_processes();
    let targets = collect_matching_tree_pids(&procs, apps, std::process::id());
    if targets.is_empty() {
        println!("No running processes matched: {}", apps.join(", "));
        return;
    }

    let total = targets.len();
    let mut updated_procs = 0;
    let mut throttled_procs = 0;
    let mut priority_reset_procs = 0;

    for pid in &targets {
        let mut proc_updated = false;
        let mut proc_throttled = false;
        let mut proc_priority_reset = false;

        for tid in read_pid_tids(*pid) {
            if set_tid_affinity(tid, &cpu_set).is_ok() {
                proc_updated = true;
            }
            let nice = get_tid_nice(tid);
            let ioprio = get_tid_ioprio(tid);
            let (reset_nice, reset_ioprio) = priority_reset_needed(nice, ioprio);
            if reset_nice || reset_ioprio {
                proc_throttled = true;
                if reset_nice && set_tid_nice(tid, 0) {
                    proc_priority_reset = true;
                }
                if reset_ioprio && set_tid_ioprio(tid, 0) {
                    proc_priority_reset = true;
                }
            }
        }

        if proc_updated {
            updated_procs += 1;
        }
        if proc_throttled {
            throttled_procs += 1;
        }
        if proc_priority_reset {
            priority_reset_procs += 1;
        }
    }

    if priority_reset_procs > 0 {
        println!(
            "Restored {updated_procs}/{total} matching process(es) (including child workers) to CPUs {cpus} and reset priority/I/O priority on {priority_reset_procs} throttled process(es)."
        );
    } else if throttled_procs > 0 {
        println!(
            "Restored {updated_procs}/{total} matching process(es) (including child workers) to CPUs {cpus} (could not reset priority on {throttled_procs} throttled process(es); try with CAP_SYS_NICE)."
        );
    } else {
        println!(
            "Restored {updated_procs}/{total} matching process(es) (including child workers) to CPUs {cpus}."
        );
    }
}

pub(crate) fn read_pid_affinity_lines(pid: u32) -> Result<Vec<String>, String> {
    let status_path = format!("/proc/{pid}/status");
    let content = fs::read_to_string(&status_path)
        .map_err(|e| format!("Could not read {status_path}: {e}"))?;
    let lines = content
        .lines()
        .filter(|line| line.starts_with("Name:") || line.starts_with("Cpus_allowed_list:"))
        .map(ToString::to_string)
        .collect();
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_child_pid_tree_for_browser_workers() {
        let procs = vec![
            ProcEntry {
                pid: 100,
                ppid: 1,
                name: "firefox".into(),
            },
            ProcEntry {
                pid: 101,
                ppid: 100,
                name: "Isolated Web Co".into(),
            },
            ProcEntry {
                pid: 102,
                ppid: 101,
                name: "Web Content".into(),
            },
            ProcEntry {
                pid: 200,
                ppid: 1,
                name: "unrelated".into(),
            },
            ProcEntry {
                pid: 300,
                ppid: 100,
                name: "ccxsplit".into(),
            },
        ];
        let pids = collect_matching_tree_pids(&procs, &["firefox".into()], 300);
        assert_eq!(pids, vec![100, 101, 102]);
    }

    #[test]
    fn parses_proc_status_name_and_ppid() {
        let sample = "Name:\tIsolated Web Co\nUmask:\t0022\nPPid:\t4242\n";
        let entry = parse_proc_status(5000, sample).expect("valid status");
        assert_eq!(entry.pid, 5000);
        assert_eq!(entry.ppid, 4242);
        assert_eq!(entry.name, "Isolated Web Co");
    }

    #[test]
    fn cpu_set_round_trips_and_skips_out_of_range_cpus() {
        let max_cpu = libc::CPU_SETSIZE as u32;
        let input = vec![0, 3, 7, 3, max_cpu, max_cpu + 17, u32::MAX];
        let (set, added) = cpu_list_to_cpu_set(&input);
        assert_eq!(added, 4);
        assert_eq!(cpu_set_to_cpu_list(&set), vec![0, 3, 7]);

        assert!(build_cpu_set_from_cpus(&[max_cpu, max_cpu + 1]).is_none());
        assert!(build_cpu_set_from_cpus(&[]).is_none());
    }

    #[test]
    fn saved_state_is_first_write_wins_and_idempotent() {
        let mut saved = SavedState::new();
        assert!(saved.is_empty());
        assert_eq!(saved.len(), 0);
        assert_eq!(saved.restore(), 0);

        let original = TidSavedState {
            cpus: vec![0, 1, 2, 3],
            nice: Some(-1),
            ioprio: Some(0),
            throttled: false,
        };
        let overwrite = TidSavedState {
            cpus: vec![4, 5],
            nice: Some(15),
            ioprio: Some(IOPRIO_IDLE_VALUE),
            throttled: true,
        };

        assert!(saved.record_if_absent(42, original.clone()));
        assert!(!saved.record_if_absent(42, overwrite));
        assert_eq!(saved.len(), 1);
        assert!(!saved.is_empty());
        assert_eq!(saved.entries.get(&42), Some(&original));

        saved.mark_throttled(42);
        assert!(saved.is_throttled(42));

        let drained = saved.drain_entries();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].0, 42);
        assert_eq!(drained[0].1.cpus, vec![0, 1, 2, 3]);
        assert_eq!(drained[0].1.nice, Some(-1));
        assert_eq!(drained[0].1.ioprio, Some(0));
        assert!(drained[0].1.throttled);
        assert!(saved.is_empty());
        assert_eq!(saved.restore(), 0);
    }

    #[test]
    fn detects_throttled_priorities_without_touching_normal_processes() {
        assert_eq!(
            priority_reset_needed(Some(15), Some(IOPRIO_IDLE_VALUE)),
            (true, true)
        );
        assert_eq!(priority_reset_needed(Some(19), Some(0)), (true, false));
        assert_eq!(
            priority_reset_needed(Some(0), Some((3 << 13) | 7)),
            (false, true)
        );
        assert_eq!(
            priority_reset_needed(Some(0), Some((2 << 13) | 4)),
            (false, false)
        );
        assert_eq!(priority_reset_needed(Some(-5), Some(0)), (false, false));
        assert_eq!(priority_reset_needed(None, None), (false, false));
    }

    #[test]
    fn saved_state_prunes_exited_tids() {
        let mut saved = SavedState::new();
        let sample = TidSavedState {
            cpus: vec![0, 1],
            nice: Some(0),
            ioprio: Some(0),
            throttled: false,
        };
        assert!(saved.record_if_absent(10, sample.clone()));
        assert!(saved.record_if_absent(20, sample.clone()));
        assert!(saved.record_if_absent(30, sample.clone()));

        assert_eq!(saved.prune_with(|tid| tid == 20), 2);
        assert_eq!(saved.len(), 1);
        assert!(saved.contains(20));
        assert!(!saved.contains(10));
        assert!(!saved.contains(30));

        let self_pid = std::process::id();
        let mut proc_saved = SavedState::new();
        assert!(proc_saved.record_if_absent(self_pid, sample.clone()));
        assert!(proc_saved.record_if_absent(u32::MAX, sample));
        assert_eq!(proc_saved.prune_exited_tids(), 1);
        assert!(proc_saved.contains(self_pid));
        assert!(!proc_saved.contains(u32::MAX));
    }
}
