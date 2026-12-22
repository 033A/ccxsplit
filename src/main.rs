use clap::{Parser, Subcommand};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};

#[derive(Parser)]
#[command(
    name = "ccxsplit",
    version,
    about = "Topology-aware Linux CPU cache-domain splitter"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Detect and display L3 cache domains (CCX/CCD)
    Info,
    /// Launch a command pinned to a specific L3 cache domain
    Run {
        #[arg(short, long, default_value_t = 0)]
        domain: usize,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// Isolate background apps, run a game, then restore background apps on exit
    Wrap {
        /// Pin the game to this L3 domain (omit with --all-cores for heavy multi-threaded games)
        #[arg(short, long, default_value_t = 0)]
        domain: usize,
        /// Leave the game on all cores while still isolating background apps
        #[arg(long, default_value_t = false)]
        all_cores: bool,
        /// Secondary L3 domain for background apps
        #[arg(short, long, default_value_t = 1)]
        bg_domain: usize,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// Check the current CPU affinity mask of a running PID
    Check { pid: u32 },
    /// Pin matching background apps to a secondary L3 domain (uses config if none passed)
    Isolate {
        #[arg(short, long, default_value_t = 1)]
        domain: usize,
        apps: Vec<String>,
    },
    /// Restore matching background apps back to all CPU cores (uses config if none passed)
    Restore { apps: Vec<String> },
}

#[derive(Deserialize)]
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
                "discord".into(),
                "obs".into(),
            ],
        }
    }
}

fn load_config() -> Config {
    let Ok(home) = env::var("HOME") else {
        return Config::default();
    };
    let path: PathBuf = Path::new(&home).join(".config/ccxsplit/config.toml");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

fn detect_l3_domains() -> Vec<String> {
    let mut domains = BTreeSet::new();
    let cpu_dir = Path::new("/sys/devices/system/cpu");

    if let Ok(entries) = fs::read_dir(cpu_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("cpu") && name_str[3..].chars().all(|c| c.is_ascii_digit()) {
                let l3_path = entry.path().join("cache/index3/shared_cpu_list");
                if let Ok(list) = fs::read_to_string(l3_path) {
                    let trimmed = list.trim().to_string();
                    if !trimmed.is_empty() {
                        domains.insert(trimmed);
                    }
                }
            }
        }
    }
    domains.into_iter().collect()
}

fn all_online_cpus() -> String {
    fs::read_to_string("/sys/devices/system/cpu/online")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "0-15".to_string())
}

fn find_pids_by_name(patterns: &[String]) -> Vec<(u32, String)> {
    let mut matches = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return matches;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        let comm_path = entry.path().join("comm");
        if let Ok(comm) = fs::read_to_string(comm_path) {
            let comm = comm.trim().to_lowercase();
            if patterns.iter().any(|p| comm.contains(&p.to_lowercase())) {
                matches.push((pid, comm));
            }
        }
    }
    matches
}

fn apply_affinity(apps: &[String], cpus: &str) {
    let targets = find_pids_by_name(apps);
    if targets.is_empty() {
        println!("No running processes matched: {}", apps.join(", "));
        return;
    }

    let mut updated = 0;
    for (pid, _) in &targets {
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
        "Updated {updated}/{} matching process(es) to CPUs {cpus}.",
        targets.len()
    );
}

fn main() {
    let cli = Cli::parse();
    let cfg = load_config();

    match cli.command {
        Commands::Info => {
            let domains = detect_l3_domains();
            if domains.is_empty() {
                eprintln!("No L3 cache domains found in /sys/devices/system/cpu.");
                exit(1);
            }
            println!("Detected {} L3 cache domain(s):", domains.len());
            for (i, cpus) in domains.iter().enumerate() {
                println!("  Domain {i}: CPUs {cpus}");
            }
        }
        Commands::Run { domain, cmd } => {
            let domains = detect_l3_domains();
            let Some(cpus) = domains.get(domain) else {
                eprintln!("Domain {domain} not found (detected {}).", domains.len());
                exit(1);
            };
            println!("Launching on Domain {domain} (CPUs {cpus})...");
            let status = Command::new("taskset")
                .args(["-c", cpus])
                .args(&cmd)
                .status()
                .expect("Failed to execute taskset");
            exit(status.code().unwrap_or(1));
        }
        Commands::Wrap {
            domain,
            all_cores,
            bg_domain,
            cmd,
        } => {
            let domains = detect_l3_domains();
            if let Some(bg_cpus) = domains.get(bg_domain) {
                apply_affinity(&cfg.background_apps, bg_cpus);
            }

            let status = if all_cores {
                println!("Launching on all cores...");
                Command::new(&cmd[0])
                    .args(&cmd[1..])
                    .status()
                    .expect("Failed to execute command")
            } else {
                let Some(game_cpus) = domains.get(domain) else {
                    eprintln!("Domain {domain} not found (detected {}).", domains.len());
                    exit(1);
                };
                println!("Launching on Domain {domain} (CPUs {game_cpus})...");
                Command::new("taskset")
                    .args(["-c", game_cpus])
                    .args(&cmd)
                    .status()
                    .expect("Failed to execute taskset")
            };

            let all_cpus = all_online_cpus();
            apply_affinity(&cfg.background_apps, &all_cpus);
            exit(status.code().unwrap_or(1));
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
            let domains = detect_l3_domains();
            let Some(cpus) = domains.get(domain) else {
                eprintln!("Domain {domain} not found (detected {}).", domains.len());
                exit(1);
            };
            let list = if apps.is_empty() {
                &cfg.background_apps
            } else {
                &apps
            };
            apply_affinity(list, cpus);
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
    fn default_config_has_common_background_apps() {
        let cfg = Config::default();
        assert!(cfg.background_apps.contains(&"firefox".to_string()));
        assert!(cfg.background_apps.contains(&"discord".to_string()));
    }

    #[test]
    fn toml_config_parses_custom_apps() {
        let raw = r#"background_apps = ["zen", "vesktop"]"#;
        let cfg: Config = toml::from_str(raw).expect("valid toml");
        assert_eq!(cfg.background_apps, vec!["zen", "vesktop"]);
    }
}
