mod affinity;
mod config;
mod proton;
mod topology;

use clap::{Parser, Subcommand};
use std::process::{Command, exit};
use topology::TopologyKind;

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

fn main() {
    let cli = Cli::parse();
    let cfg = config::load_config();

    match cli.command {
        Commands::Info => {
            let topo = topology::detect_topology();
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
        Commands::Init { force } => match config::write_default_config(force) {
            Ok(path) => println!("Wrote default config to {}", path.display()),
            Err(msg) => {
                eprintln!("{msg}");
                exit(1);
            }
        },
        Commands::Run {
            domain,
            proton,
            cmd,
        } => {
            let topo = topology::detect_topology();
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
            exit(proton::run_pinned(&target.cpus, proton, &cmd));
        }
        Commands::Wrap {
            domain,
            all_cores,
            bg_domain,
            proton,
            cmd,
        } => {
            let topo = topology::detect_topology();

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
                affinity::apply_affinity(&cfg.background_apps, &bg.cpus);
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
                proton::run_pinned(&target.cpus, proton, &cmd)
            } else {
                println!("Launching on all cores...");
                let status = Command::new(&cmd[0])
                    .args(&cmd[1..])
                    .status()
                    .expect("Failed to execute command");
                status.code().unwrap_or(1)
            };

            if isolated_bg {
                let all_cpus = topology::all_online_cpus();
                affinity::apply_affinity(&cfg.background_apps, &all_cpus);
            }
            exit(exit_code);
        }
        Commands::Check { pid } => match affinity::read_pid_affinity_lines(pid) {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
            }
            Err(msg) => {
                eprintln!("{msg}");
                exit(1);
            }
        },
        Commands::Isolate { domain, apps } => {
            let topo = topology::detect_topology();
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
            affinity::apply_affinity(list, &target.cpus);
        }
        Commands::Restore { apps } => {
            let all_cpus = topology::all_online_cpus();
            let list = if apps.is_empty() {
                &cfg.background_apps
            } else {
                &apps
            };
            affinity::apply_affinity(list, &all_cpus);
        }
    }
}
