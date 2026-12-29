use crate::topology::{CpuDomain, expand_cpu_list};
use std::collections::BTreeSet;
use std::process::Command;

fn format_cpu_list(cpus: &[u32]) -> Option<String> {
    if cpus.is_empty() {
        return None;
    }
    let list = cpus
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("{}:{list}", cpus.len()))
}

fn expand_smt_paired(spec: &str) -> Vec<u32> {
    let chunks: Vec<&str> = spec
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();

    if chunks.len() == 2 {
        let first = expand_cpu_list(chunks[0]);
        let second = expand_cpu_list(chunks[1]);
        if !first.is_empty() && first.len() == second.len() {
            let mut paired = Vec::with_capacity(first.len() * 2);
            for (a, b) in first.into_iter().zip(second) {
                paired.push(a);
                paired.push(b);
            }
            return paired;
        }
    }

    expand_cpu_list(spec)
}

fn apply_wine_topology(command: &mut Command, wine_topology: Option<&str>) {
    if let Some(topo) = wine_topology {
        println!("Exporting WINE_CPU_TOPOLOGY={topo}");
        command.env("WINE_CPU_TOPOLOGY", topo);
    }
}

pub(crate) fn format_wine_topology(spec: &str) -> Option<String> {
    let cpus = expand_cpu_list(spec);
    format_cpu_list(&cpus)
}

pub(crate) fn build_partial_wine_topology(
    domains: &[CpuDomain],
    target_threads: usize,
) -> Option<String> {
    if target_threads == 0 {
        return None;
    }

    let mut selected = BTreeSet::new();
    for domain in domains {
        for cpu in expand_smt_paired(&domain.cpus) {
            if selected.len() >= target_threads {
                break;
            }
            selected.insert(cpu);
        }
        if selected.len() >= target_threads {
            break;
        }
    }

    let cpus: Vec<u32> = selected.into_iter().collect();
    format_cpu_list(&cpus)
}

pub(crate) fn run_pinned(cpus: &str, wine_topology: Option<&str>, cmd: &[String]) -> i32 {
    let mut command = Command::new("taskset");
    command.args(["-c", cpus]).args(cmd);
    apply_wine_topology(&mut command, wine_topology);

    let status = command.status().expect("Failed to execute taskset");
    status.code().unwrap_or(1)
}

pub(crate) fn run_unpinned(wine_topology: Option<&str>, cmd: &[String]) -> i32 {
    let Some((program, args)) = cmd.split_first() else {
        eprintln!("No command specified.");
        return 1;
    };

    let mut command = Command::new(program);
    command.args(args);
    apply_wine_topology(&mut command, wine_topology);

    let status = command
        .status()
        .unwrap_or_else(|err| panic!("Failed to execute {program}: {err}"));
    status.code().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dual_ccx_domains() -> Vec<CpuDomain> {
        vec![
            CpuDomain {
                label: "L3 CCX/CCD 0".into(),
                cpus: "0-3,8-11".into(),
                cache_size_kb: None,
            },
            CpuDomain {
                label: "L3 CCX/CCD 1".into(),
                cpus: "4-7,12-15".into(),
                cache_size_kb: None,
            },
        ]
    }

    #[test]
    fn formats_wine_topology() {
        assert_eq!(
            format_wine_topology("0-3,8-11"),
            Some("8:0,1,2,3,8,9,10,11".to_string())
        );
    }

    #[test]
    fn builds_partial_topology_keeping_smt_pairs() {
        let domains = dual_ccx_domains();
        assert_eq!(
            build_partial_wine_topology(&domains, 12),
            Some("12:0,1,2,3,4,5,8,9,10,11,12,13".to_string())
        );
    }

    #[test]
    fn partial_topology_clamps_to_available_cpus() {
        let domains = dual_ccx_domains();
        assert_eq!(
            build_partial_wine_topology(&domains, 64),
            Some("16:0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15".to_string())
        );
    }

    #[test]
    fn partial_topology_returns_none_for_zero_threads() {
        let domains = dual_ccx_domains();
        assert_eq!(build_partial_wine_topology(&domains, 0), None);
    }

    #[test]
    fn partial_topology_returns_none_for_empty_domains() {
        assert_eq!(build_partial_wine_topology(&[], 8), None);
    }

    #[test]
    fn partial_topology_falls_back_for_non_paired_and_uneven_specs() {
        let domains = vec![
            CpuDomain {
                label: "Domain 0".into(),
                cpus: "0-3".into(),
                cache_size_kb: None,
            },
            CpuDomain {
                label: "Domain 1".into(),
                cpus: "4-5,8".into(),
                cache_size_kb: None,
            },
        ];
        assert_eq!(
            build_partial_wine_topology(&domains, 6),
            Some("6:0,1,2,3,4,5".to_string())
        );
    }
}
