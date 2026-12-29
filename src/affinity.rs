use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub(crate) struct ProcEntry {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    pub(crate) name: String,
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

pub(crate) fn apply_affinity(apps: &[String], cpus: &str) {
    let procs = snapshot_processes();
    let targets = collect_matching_tree_pids(&procs, apps, std::process::id());
    if targets.is_empty() {
        println!("No running processes matched: {}", apps.join(", "));
        return;
    }

    let mut updated = 0;
    for pid in &targets {
        let ok = Command::new("taskset")
            .args(["-apc", cpus, &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            updated += 1;
        }
    }
    println!(
        "Updated {updated}/{} matching process(es) (including child workers) to CPUs {cpus}.",
        targets.len()
    );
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
}
