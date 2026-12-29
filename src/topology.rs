use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CpuDomain {
    pub(crate) label: String,
    pub(crate) cpus: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TopologyKind {
    IntelHybrid,
    L3Cache,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Topology {
    pub(crate) kind: TopologyKind,
    pub(crate) domains: Vec<CpuDomain>,
}

pub(crate) fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn expand_cpu_list(spec: &str) -> Vec<u32> {
    let mut cpus = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            if let (Ok(s), Ok(e)) = (start.trim().parse::<u32>(), end.trim().parse::<u32>())
                && s <= e
            {
                cpus.extend(s..=e);
            }
        } else if let Ok(cpu) = part.parse::<u32>() {
            cpus.push(cpu);
        }
    }
    cpus
}

pub(crate) fn first_cpu_id(spec: &str) -> u32 {
    expand_cpu_list(spec).into_iter().min().unwrap_or(u32::MAX)
}

pub(crate) fn detect_intel_hybrid() -> Option<Topology> {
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

pub(crate) fn detect_l3_domains() -> Topology {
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

pub(crate) fn detect_topology() -> Topology {
    detect_intel_hybrid().unwrap_or_else(detect_l3_domains)
}

pub(crate) fn all_online_cpus() -> String {
    read_trimmed("/sys/devices/system/cpu/online").unwrap_or_else(|| "0-15".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_cpu_list() {
        assert_eq!(expand_cpu_list("0-3,8-11"), vec![0, 1, 2, 3, 8, 9, 10, 11]);
    }

    #[test]
    fn orders_first_cpu_id() {
        assert!(first_cpu_id("8-15,24-31") < first_cpu_id("16-23,32-39"));
    }
}
