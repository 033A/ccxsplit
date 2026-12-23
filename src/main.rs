use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};

#[derive(Parser)]
#[command(
    name = "ccxsplit",
    version,
    about = "Topology-aware Linux CPU cache-domain and hybrid-core splitter"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Detect and display CPU topology domains (AMD L3 CCX/CCD or Intel hybrid cores)
    Info,
    /// Generate a default ~/.config/ccxsplit/config.toml file
    Init {
        /// Overwrite an existing config.toml
        #[arg(short, long, default_value_t = false)]
        force: bool,
    },
    /// Launch a command pinned to a specific CPU domain
    Run {
        #[arg(short, long, default_value_t = 0)]
        domain: usize,
        /// Export WINE_CPU_TOPOLOGY matching the chosen domain for Proton/Wine games
        #[arg(long, default_value_t = false)]
        proton: bool,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// Isolate background apps, run a game, then restore background apps on exit
    Wrap {
        /// Pin the game to this CPU domain (omit with --all-cores for heavy multi-threaded games)
        #[arg(short, long, default_value_t = 0)]
        domain: usize,
        /// Leave the game on all cores while still isolating background apps
        #[arg(long, default_value_t = false)]
        all_cores: bool,
        /// Secondary CPU domain for background apps
        #[arg(short, long, default_value_t = 1)]
        bg_domain: usize,
        /// Export WINE_CPU_TOPOLOGY matching --domain for Proton/Wine games (ignored with --all-cores)
        #[arg(long, default_value_t = false)]
        proton: bool,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// Check the current CPU affinity mask of a running PID
    Check { pid: u32 },
    /// Pin matching background apps (and their child processes) to a secondary domain
    Isolate {
        #[arg(short, long, default_value_t = 1)]
        domain: usize,
        apps: Vec<String>,
    },
    /// Restore matching background apps (and their child processes) back to all CPU cores
    Restore { apps: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Config {
    background_apps: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            background_apps: vec![
                "firefox".into(),
                "chrome".into(),
                "brave".into(),
                "msedge".into(),
                "discord".into(),
                "obs".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CpuDomain {
    label: String,
    cpus: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TopologyKind {
    IntelHybrid,
    L3Cache,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Topology {
    kind: TopologyKind,
    domains: Vec<CpuDomain>,
}

#[derive(Debug, Clone)]
struct ProcEntry {
    pid: u32,
    ppid: u32,
    name: String,
}

fn config_path() -> Option<PathBuf> {
    env::var("HOME")
        .ok()
        .map(|home| Path::new(&home).join(".config/ccxsplit/config.toml"))
}

fn load_config() -> Config {
    let Some(path) = config_path() else {
        return Config::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn expand_cpu_list(spec: &str) -> Vec<u32> {
    let mut cpus = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            if let (Ok(s), Ok(e)) = (start.trim().parse::<u32>(), end.trim().parse::<u32>()) {
                if s <= e {
                    cpus.extend(s..=e);
                }
            }
        } else if let Ok(cpu) = part.parse::<u32>() {
            cpus.push(cpu);
        }
    }
    cpus
}

fn first_cpu_id(spec: &str) -> u32 {
    expand_cpu_list(spec).into_iter().min().unwrap_or(u32::MAX)
}

fn format_wine_topology(spec: &str) -> Option<String> {
    let cpus = expand_cpu_list(spec);
    if cpus.is_empty() {
        return None;
    }
    let list = cpus
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("{}:{list}", cpus.len()))
}

fn detect_intel_hybrid() -> Option<Topology> {
    let p_cores = read_trimmed("/sys/devices/cpu_core/cpus")?;
    let e_cores = read_trimmed("/sys/devices/cpu_atom/cpus");
    let lpe_cores = read_trimmed("/sys/devices/cpu_lowpower/cpus");

    if e_cores.is_none() && lpe_cores.is_none() {
        return None;
    }

    let mut domains = vec![CpuDomain {
        label: "P-cores".into(),
        cpus: p_cores,
    }];
    if let Some(cpus) = e_cores {
        domains.push(CpuDomain {
            label: "E-cores".into(),
            cpus,
        });
    }
    if let Some(cpus) = lpe_cores {
        domains.push(CpuDomain {
            label: "LP-E-cores".into(),
            cpus,
        });
    }

    Some(Topology {
        kind: TopologyKind::IntelHybrid,
        domains,
    })
}

fn detect_l3_domains() -> Topology {
    let mut unique = BTreeSet::new();
    let cpu_dir = Path::new("/sys/devices/system/cpu");

    if let Ok(entries) = fs::read_dir(cpu_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("cpu") && name_str[3..].chars().all(|c| c.is_ascii_digit()) {
                let l3_path = entry.path().join("cache/index3/shared_cpu_list");
                if let Some(list) = read_trimmed(l3_path) {
                    unique.insert(list);
                }
            }
        }
    }

    let mut sorted: Vec<String> = unique.into_iter().collect();
    sorted.sort_by_key(|spec| first_cpu_id(spec));

    let domains = sorted
        .into_iter()
        .enumerate()
        .map(|(i, cpus)| CpuDomain {
            label: format!("L3 CCX/CCD {i}"),
            cpus,
        })
        .collect();

    Topology {
        kind: TopologyKind::L3Cache,
        domains,
    }
}

fn detect_topology() -> Topology {
    detect_intel_hybrid().unwrap_or_else(detect_l3_domains)
}

fn all_online_cpus() -> String {
    read_trimmed("/sys/devices/system/cpu/online").unwrap_or_else(|| "0-15".to_string())
}

fn parse_proc_status(pid: u32, content: &str) -> Option<ProcEntry> {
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

fn snapshot_processes() -> Vec<ProcEntry> {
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
        if let Ok(content) = fs::read_to_string(status_path) {
            if let Some(proc_entry) = parse_proc_status(pid, &content) {
                procs.push(proc_entry);
            }
        }
    }
    procs
}

fn collect_matching_tree_pids(procs: &[ProcEntry], patterns: &[String], self_pid: u32) -> Vec<u32> {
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
        if lower_patterns.iter().any(|pat| lower_name.contains(pat)) && p.pid != self_pid {
            if visited.insert(p.pid) {
                queue.push_back(p.pid);
            }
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

fn apply_affinity(apps: &[String], cpus: &str) {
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

fn run_pinned(cpus: &str, proton: bool, cmd: &[String]) -> i32 {
    let mut command = Command::new("taskset");
    command.args(["-c", cpus]).args(cmd);

    if proton {
        if let Some(topo) = format_wine_topology(cpus) {
            println!("Exporting WINE_CPU_TOPOLOGY={topo}");
            command.env("WINE_CPU_TOPOLOGY", topo);
        }
    }

    let status = command.status().expect("Failed to execute taskset");
    status.code().unwrap_or(1)
}

fn main() {
    let cli = Cli::parse();
    let cfg = load_config();

    match cli.command {
        Commands::Info => {
            let topo = detect_topology();
            if topo.domains.is_empty() {
                eprintln!("No CPU topology domains found in /sys/devices.");
                exit(1);
            }
            let kind_str = match topo.kind {
                TopologyKind::IntelHybrid => "Intel hybrid domain(s)",
                TopologyKind::L3Cache => "L3 cache domain(s)",
            };
            println!("Detected {} {kind_str}:", topo.domains.len());
            for (i, d) in topo.domains.iter().enumerate() {
                println!("  Domain {i} ({}): CPUs {}", d.label, d.cpus);
            }
        }
        Commands::Init { force } => {
            let Some(path) = config_path() else {
                eprintln!("Could not determine HOME directory.");
                exit(1);
            };
            if path.exists() && !force {
                eprintln!(
                    "Config already exists at {} (use --force to overwrite).",
                    path.display()
                );
                exit(1);
            }
            if let Some(parent) = path.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    eprintln!("Failed to create {}: {e}", parent.display());
                    exit(1);
                }
            }
            let content =
                toml::to_string_pretty(&Config::default()).expect("Failed to serialize config");
            if let Err(e) = fs::write(&path, content) {
                eprintln!("Failed to write {}: {e}", path.display());
                exit(1);
            }
            println!("Wrote default config to {}", path.display());
        }
        Commands::Run {
            domain,
            proton,
            cmd,
        } => {
            let topo = detect_topology();
            let Some(target) = topo.domains.get(domain) else {
                eprintln!(
                    "Domain {domain} not found (detected {}).",
                    topo.domains.len()
                );
                exit(1);
            };
            println!(
                "Launching on Domain {domain} ({}: CPUs {})...",
                target.label, target.cpus
            );
            exit(run_pinned(&target.cpus, proton, &cmd));
        }
        Commands::Wrap {
            domain,
            all_cores,
            bg_domain,
            proton,
            cmd,
        } => {
            let topo = detect_topology();

            // Validate game domain before touching background apps
            let game_domain = if all_cores {
                None
            } else {
                match topo.domains.get(domain) {
                    Some(d) => Some(d),
                    None => {
                        eprintln!(
                            "Domain {domain} not found (detected {}).",
                            topo.domains.len()
                        );
                        exit(1);
                    }
                }
            };

            let isolated_bg = if let Some(bg) = topo.domains.get(bg_domain) {
                apply_affinity(&cfg.background_apps, &bg.cpus);
                true
            } else {
                eprintln!(
                    "Warning: background domain {bg_domain} not found (detected {}); skipping isolation.",
                    topo.domains.len()
                );
                false
            };

            let exit_code = if let Some(target) = game_domain {
                println!(
                    "Launching on Domain {domain} ({}: CPUs {})...",
                    target.label, target.cpus
                );
                run_pinned(&target.cpus, proton, &cmd)
            } else {
                println!("Launching on all cores...");
                let status = Command::new(&cmd[0])
                    .args(&cmd[1..])
                    .status()
                    .expect("Failed to execute command");
                status.code().unwrap_or(1)
            };

            if isolated_bg {
                let all_cpus = all_online_cpus();
                apply_affinity(&cfg.background_apps, &all_cpus);
            }
            exit(exit_code);
        }
        Commands::Check { pid } => {
            let status_path = format!("/proc/{pid}/status");
            match fs::read_to_string(&status_path) {
                Ok(content) => {
                    for line in content.lines() {
                        if line.starts_with("Name:") || line.starts_with("Cpus_allowed_list:") {
                            println!("{line}");
                        }
                    }
                }
                Err(e) => {
                    eprintln!("Could not read {status_path}: {e}");
                    exit(1);
                }
            }
        }
        Commands::Isolate { domain, apps } => {
            let topo = detect_topology();
            let Some(target) = topo.domains.get(domain) else {
                eprintln!(
                    "Domain {domain} not found (detected {}).",
                    topo.domains.len()
                );
                exit(1);
            };
            let list = if apps.is_empty() {
                &cfg.background_apps
            } else {
                &apps
            };
            apply_affinity(list, &target.cpus);
        }
        Commands::Restore { apps } => {
            let all_cpus = all_online_cpus();
            let list = if apps.is_empty() {
                &cfg.background_apps
            } else {
                &apps
            };
            apply_affinity(list, &all_cpus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_includes_msedge_and_common_apps() {
        let cfg = Config::default();
        assert!(cfg.background_apps.contains(&"firefox".to_string()));
        assert!(cfg.background_apps.contains(&"msedge".to_string()));
        assert!(cfg.background_apps.contains(&"discord".to_string()));
    }

    #[test]
    fn toml_config_roundtrip() {
        let cfg = Config::default();
        let serialized = toml::to_string_pretty(&cfg).expect("serialize");
        let parsed: Config = toml::from_str(&serialized).expect("deserialize");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn expands_cpu_list_and_formats_wine_topology() {
        assert_eq!(expand_cpu_list("0-3,8-11"), vec![0, 1, 2, 3, 8, 9, 10, 11]);
        assert_eq!(
            format_wine_topology("0-3,8-11"),
            Some("8:0,1,2,3,8,9,10,11".to_string())
        );
        assert!(first_cpu_id("8-15,24-31") < first_cpu_id("16-23,32-39"));
    }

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
