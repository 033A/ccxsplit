mod affinity;
mod config;
mod proton;
mod topology;

use clap::{Parser, Subcommand};
use std::collections::BTreeSet;
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use topology::{PreferMode, TopologyKind};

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
    Info {
        /// Domain ordering preference for L3 cache domains
        #[arg(long, value_enum, default_value_t = PreferMode::Cache)]
        prefer: PreferMode,
    },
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
        /// Export a partial WINE_CPU_TOPOLOGY spanning N logical threads across domains
        #[arg(long)]
        proton_threads: Option<usize>,
        /// Domain ordering preference for L3 cache domains
        #[arg(long, value_enum, default_value_t = PreferMode::Cache)]
        prefer: PreferMode,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// Isolate background apps, run a game, then restore background apps on exit
    Wrap {
        /// Load settings from a named [profiles.<name>] section in config.toml
        #[arg(long)]
        profile: Option<String>,
        /// Pin the game to this CPU domain (omit with --all-cores for heavy multi-threaded games)
        #[arg(short, long)]
        domain: Option<usize>,
        /// Leave the game on all cores while still isolating background apps
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true
        )]
        all_cores: Option<bool>,
        /// Secondary CPU domain for background apps
        #[arg(short, long)]
        bg_domain: Option<usize>,
        /// Export WINE_CPU_TOPOLOGY matching --domain for Proton/Wine games (ignored with --all-cores)
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true
        )]
        proton: Option<bool>,
        /// Export a partial WINE_CPU_TOPOLOGY spanning N logical threads across domains
        #[arg(long)]
        proton_threads: Option<usize>,
        /// Lower scheduling priority (nice) of isolated background apps
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true
        )]
        throttle_bg: Option<bool>,
        /// Domain ordering preference for L3 cache domains
        #[arg(long, value_enum)]
        prefer: Option<PreferMode>,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// Check the current CPU affinity mask of a running PID
    Check { pid: u32 },
    /// Pin matching background apps (and their child processes) to a secondary domain
    Isolate {
        #[arg(short, long, default_value_t = 1)]
        domain: usize,
        /// Domain ordering preference for L3 cache domains
        #[arg(long, value_enum, default_value_t = PreferMode::Cache)]
        prefer: PreferMode,
        /// Lower scheduling priority (nice) of isolated background apps
        #[arg(long, default_value_t = false)]
        throttle_bg: bool,
        apps: Vec<String>,
    },
    /// Restore matching background apps (and their child processes) back to all CPU cores
    Restore { apps: Vec<String> },
}

#[derive(Debug, PartialEq, Eq)]
struct WrapOptions {
    domain: usize,
    all_cores: bool,
    bg_domain: usize,
    proton: bool,
    proton_threads: Option<usize>,
    throttle_bg: bool,
    prefer: PreferMode,
    background_apps: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn resolve_wrap_options(
    cfg: &config::Config,
    profile_name: Option<&str>,
    cli_domain: Option<usize>,
    cli_all_cores: Option<bool>,
    cli_bg_domain: Option<usize>,
    cli_proton: Option<bool>,
    cli_proton_threads: Option<usize>,
    cli_throttle_bg: Option<bool>,
    cli_prefer: Option<PreferMode>,
) -> Result<WrapOptions, String> {
    let profile = match profile_name {
        Some(name) => Some(
            cfg.profiles
                .get(name)
                .ok_or_else(|| format!("Profile '{name}' not found in config."))?,
        ),
        None => None,
    };

    let domain = cli_domain.or(profile.and_then(|p| p.domain)).unwrap_or(0);
    let bg_domain = cli_bg_domain
        .or(profile.and_then(|p| p.bg_domain))
        .unwrap_or(1);
    let all_cores = cli_all_cores
        .or(profile.and_then(|p| p.all_cores))
        .unwrap_or(false);
    let proton = cli_proton
        .or(profile.and_then(|p| p.proton))
        .unwrap_or(false);
    let proton_threads = cli_proton_threads.or(profile.and_then(|p| p.proton_threads));
    let throttle_bg = cli_throttle_bg
        .or(profile.and_then(|p| p.throttle_bg))
        .unwrap_or(false);
    let prefer = cli_prefer
        .or(profile.and_then(|p| p.prefer))
        .unwrap_or(PreferMode::Cache);
    let background_apps = profile
        .and_then(|p| p.background_apps.clone())
        .unwrap_or_else(|| cfg.background_apps.clone());

    Ok(WrapOptions {
        domain,
        all_cores,
        bg_domain,
        proton,
        proton_threads,
        throttle_bg,
        prefer,
        background_apps,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct WineTopologyResolution {
    topology: Option<String>,
    warning: Option<String>,
}

fn resolve_wine_topology(
    domains: &[topology::CpuDomain],
    pinned_domain: Option<&topology::CpuDomain>,
    proton: bool,
    proton_threads: Option<usize>,
) -> WineTopologyResolution {
    if let Some(n) = proton_threads {
        if let Some(target) = pinned_domain {
            let available = topology::expand_cpu_list(&target.cpus)
                .into_iter()
                .collect::<BTreeSet<_>>()
                .len();
            let warning = (n > available).then(|| {
                format!(
                    "Warning: --proton-threads {n} exceeds pinned domain '{}' ({available} CPUs); clamping to {available}.",
                    target.label
                )
            });
            let clamped = n.min(available);
            let topology =
                proton::build_partial_wine_topology(std::slice::from_ref(target), clamped);
            WineTopologyResolution { topology, warning }
        } else {
            WineTopologyResolution {
                topology: proton::build_partial_wine_topology(domains, n),
                warning: None,
            }
        }
    } else if proton && let Some(target) = pinned_domain {
        WineTopologyResolution {
            topology: proton::format_wine_topology(&target.cpus),
            warning: None,
        }
    } else {
        WineTopologyResolution {
            topology: None,
            warning: None,
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let cfg = config::load_config();

    match cli.command {
        Commands::Info { prefer } => {
            let topo = topology::detect_topology(prefer);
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
                let cache_suffix = d
                    .format_cache_size()
                    .map(|size| format!(" [L3: {size}]"))
                    .unwrap_or_default();
                println!("  Domain {i} ({}): CPUs {}{cache_suffix}", d.label, d.cpus);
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
            proton_threads,
            prefer,
            cmd,
        } => {
            let topo = topology::detect_topology(prefer);
            let Some(target) = topo.domains.get(domain) else {
                eprintln!(
                    "Domain {domain} not found (detected {}).",
                    topo.domains.len()
                );
                exit(1);
            };
            let resolution =
                resolve_wine_topology(&topo.domains, Some(target), proton, proton_threads);
            if let Some(warning) = resolution.warning {
                eprintln!("{warning}");
            }
            println!(
                "Launching on Domain {domain} ({}: CPUs {})...",
                target.label, target.cpus
            );
            exit(proton::run_pinned(
                &target.cpus,
                resolution.topology.as_deref(),
                &cmd,
            ));
        }
        Commands::Wrap {
            profile,
            domain,
            all_cores,
            bg_domain,
            proton,
            proton_threads,
            throttle_bg,
            prefer,
            cmd,
        } => {
            let opts = match resolve_wrap_options(
                &cfg,
                profile.as_deref(),
                domain,
                all_cores,
                bg_domain,
                proton,
                proton_threads,
                throttle_bg,
                prefer,
            ) {
                Ok(opts) => opts,
                Err(msg) => {
                    eprintln!("{msg}");
                    exit(1);
                }
            };

            let topo = topology::detect_topology(opts.prefer);

            // Validate game domain before touching background apps
            let game_domain = if opts.all_cores {
                None
            } else {
                match topo.domains.get(opts.domain) {
                    Some(d) => Some(d),
                    None => {
                        eprintln!(
                            "Domain {} not found (detected {}).",
                            opts.domain,
                            topo.domains.len()
                        );
                        exit(1);
                    }
                }
            };

            let resolution =
                resolve_wine_topology(&topo.domains, game_domain, opts.proton, opts.proton_threads);
            if let Some(warning) = resolution.warning {
                eprintln!("{warning}");
            }

            let stop_flag = Arc::new(AtomicBool::new(false));
            let saved = Arc::new(Mutex::new(affinity::SavedState::new()));

            let handler_stop = Arc::clone(&stop_flag);
            let handler_saved = Arc::clone(&saved);
            if let Err(err) = ctrlc::set_handler(move || {
                handler_stop.store(true, Ordering::SeqCst);
                let mut guard = handler_saved.lock().unwrap_or_else(|e| e.into_inner());
                guard.restore();
                exit(130);
            }) && !matches!(err, ctrlc::Error::MultipleHandlers)
            {
                eprintln!("Warning: failed to install signal handler: {err}");
            }

            let mut watcher = if let Some(bg) = topo.domains.get(opts.bg_domain) {
                let apps = opts.background_apps;
                {
                    let mut guard = saved.lock().unwrap_or_else(|e| e.into_inner());
                    affinity::apply_affinity_with_state(
                        &apps,
                        &bg.cpus,
                        opts.throttle_bg,
                        &mut guard,
                    );
                }
                Some(affinity::BgWatcher::start(
                    apps,
                    bg.cpus.clone(),
                    opts.throttle_bg,
                    Arc::clone(&saved),
                    Arc::clone(&stop_flag),
                ))
            } else {
                eprintln!(
                    "Warning: background domain {} not found (detected {}); skipping isolation.",
                    opts.bg_domain,
                    topo.domains.len()
                );
                None
            };

            let exit_code = if let Some(target) = game_domain {
                println!(
                    "Launching on Domain {} ({}: CPUs {})...",
                    opts.domain, target.label, target.cpus
                );
                proton::run_pinned(&target.cpus, resolution.topology.as_deref(), &cmd)
            } else {
                println!("Launching on all cores...");
                proton::run_unpinned(resolution.topology.as_deref(), &cmd)
            };

            stop_flag.store(true, Ordering::SeqCst);
            if let Some(mut w) = watcher.take() {
                w.stop();
            }
            saved.lock().unwrap_or_else(|e| e.into_inner()).restore();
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
        Commands::Isolate {
            domain,
            prefer,
            throttle_bg,
            apps,
        } => {
            let topo = topology::detect_topology(prefer);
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
            affinity::apply_affinity(list, &target.cpus, throttle_bg);
        }
        Commands::Restore { apps } => {
            let all_cpus = topology::all_online_cpus();
            let list = if apps.is_empty() {
                &cfg.background_apps
            } else {
                &apps
            };
            affinity::restore_affinity(list, &all_cpus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_cli_parses_bare_and_explicit_bool_flags() {
        let cli = Cli::try_parse_from(["ccxsplit", "wrap", "--proton", "--throttle-bg", "game"])
            .expect("parse bare bool flags");
        match cli.command {
            Commands::Wrap {
                proton,
                throttle_bg,
                all_cores,
                cmd,
                ..
            } => {
                assert_eq!(proton, Some(true));
                assert_eq!(throttle_bg, Some(true));
                assert_eq!(all_cores, None);
                assert_eq!(cmd, vec!["game"]);
            }
            _ => panic!("expected wrap command"),
        }

        let cli = Cli::try_parse_from([
            "ccxsplit",
            "wrap",
            "--proton=false",
            "--all-cores=false",
            "--",
            "game",
            "--flag",
        ])
        .expect("parse explicit false flags");
        match cli.command {
            Commands::Wrap {
                proton,
                all_cores,
                cmd,
                ..
            } => {
                assert_eq!(proton, Some(false));
                assert_eq!(all_cores, Some(false));
                assert_eq!(cmd, vec!["game", "--flag"]);
            }
            _ => panic!("expected wrap command"),
        }
    }

    #[test]
    fn wrap_profile_overrides_defaults_and_cli_overrides_profile() {
        let mut cfg = config::Config::default();
        cfg.profiles.insert(
            "competitive".into(),
            config::Profile {
                domain: Some(1),
                bg_domain: Some(0),
                all_cores: Some(false),
                proton: Some(true),
                proton_threads: Some(12),
                throttle_bg: Some(true),
                prefer: Some(PreferMode::Freq),
                background_apps: Some(vec!["discord".into()]),
            },
        );

        let from_profile = resolve_wrap_options(
            &cfg,
            Some("competitive"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("profile resolves");
        assert_eq!(from_profile.domain, 1);
        assert_eq!(from_profile.bg_domain, 0);
        assert!(!from_profile.all_cores);
        assert!(from_profile.proton);
        assert_eq!(from_profile.proton_threads, Some(12));
        assert!(from_profile.throttle_bg);
        assert_eq!(from_profile.prefer, PreferMode::Freq);
        assert_eq!(from_profile.background_apps, vec!["discord"]);

        let overridden = resolve_wrap_options(
            &cfg,
            Some("competitive"),
            Some(0),
            Some(true),
            None,
            Some(false),
            Some(8),
            Some(false),
            Some(PreferMode::Cache),
        )
        .expect("override resolves");
        assert_eq!(overridden.domain, 0);
        assert_eq!(overridden.bg_domain, 0);
        assert!(overridden.all_cores);
        assert!(!overridden.proton);
        assert_eq!(overridden.proton_threads, Some(8));
        assert!(!overridden.throttle_bg);
        assert_eq!(overridden.prefer, PreferMode::Cache);
        assert_eq!(overridden.background_apps, vec!["discord"]);

        assert!(
            resolve_wrap_options(
                &cfg,
                Some("missing"),
                None,
                None,
                None,
                None,
                None,
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn resolve_wine_topology_prefers_partial_threads() {
        let domains = vec![
            topology::CpuDomain {
                label: "CCD 0".into(),
                cpus: "0-3".into(),
                cache_size_kb: Some(32768),
            },
            topology::CpuDomain {
                label: "CCD 1".into(),
                cpus: "4-7".into(),
                cache_size_kb: Some(32768),
            },
        ];

        assert_eq!(
            resolve_wine_topology(&domains, Some(&domains[0]), true, None),
            WineTopologyResolution {
                topology: proton::format_wine_topology("0-3"),
                warning: None,
            }
        );
        assert_eq!(
            resolve_wine_topology(&domains, None, true, None),
            WineTopologyResolution {
                topology: None,
                warning: None,
            }
        );
        assert_eq!(
            resolve_wine_topology(&domains, None, false, Some(6)),
            WineTopologyResolution {
                topology: proton::build_partial_wine_topology(&domains, 6),
                warning: None,
            }
        );
        assert_eq!(
            resolve_wine_topology(&domains, Some(&domains[0]), true, Some(2)),
            WineTopologyResolution {
                topology: proton::build_partial_wine_topology(&domains[..1], 2),
                warning: None,
            }
        );
    }

    #[test]
    fn resolve_wine_topology_clamps_and_warns_when_pinned_exceeds_domain() {
        let domains = vec![
            topology::CpuDomain {
                label: "L3 CCX/CCD 0".into(),
                cpus: "0-3,8-11".into(),
                cache_size_kb: Some(32768),
            },
            topology::CpuDomain {
                label: "L3 CCX/CCD 1".into(),
                cpus: "4-7,12-15".into(),
                cache_size_kb: Some(32768),
            },
        ];

        let clamped = resolve_wine_topology(&domains, Some(&domains[0]), false, Some(12));
        assert_eq!(clamped.topology, Some("8:0,1,2,3,8,9,10,11".to_string()));
        let warning = clamped.warning.expect("expected clamp warning");
        assert!(warning.contains("12"));
        assert!(warning.contains("8"));

        let domain1 = resolve_wine_topology(&domains, Some(&domains[1]), false, Some(4));
        assert_eq!(domain1.topology, Some("4:4,5,12,13".to_string()));
        assert_eq!(domain1.warning, None);

        let unpinned = resolve_wine_topology(&domains, None, false, Some(12));
        assert_eq!(
            unpinned.topology,
            Some("12:0,1,2,3,4,5,8,9,10,11,12,13".to_string())
        );
        assert_eq!(unpinned.warning, None);
    }
}
