use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PreferMode {
    #[default]
    Cache,
    Freq,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CpuDomain {
    pub(crate) label: String,
    pub(crate) cpus: String,
    pub(crate) cache_size_kb: Option<u64>,
}

impl CpuDomain {
    pub(crate) fn format_cache_size(&self) -> Option<String> {
        self.cache_size_kb.map(format_cache_size_kb)
    }
}

pub(crate) fn format_cache_size_kb(kb: u64) -> String {
    if kb >= 1024 && kb.is_multiple_of(1024) {
        format!("{} MB", kb / 1024)
    } else if kb >= 1024 {
        format!("{:.1} MB", kb as f64 / 1024.0)
    } else {
        format!("{kb} KB")
    }
}

fn parse_cache_size_kb(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(num) = trimmed
        .strip_suffix('K')
        .or_else(|| trimmed.strip_suffix('k'))
    {
        return num.trim().parse::<u64>().ok();
    }

    if let Some(num) = trimmed
        .strip_suffix('M')
        .or_else(|| trimmed.strip_suffix('m'))
    {
        return num.trim().parse::<u64>().ok()?.checked_mul(1024);
    }

    let bytes = trimmed
        .strip_suffix('B')
        .or_else(|| trimmed.strip_suffix('b'))
        .unwrap_or(trimmed);
    bytes.trim().parse::<u64>().ok().map(|b| b / 1024)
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

fn is_cpu_dir_name(name: &str) -> bool {
    name.strip_prefix("cpu")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

fn collect_l3_domains_from_sysfs() -> BTreeMap<String, Option<u64>> {
    let mut domains: BTreeMap<String, Option<u64>> = BTreeMap::new();
    let cpu_dir = Path::new("/sys/devices/system/cpu");

    let Ok(entries) = fs::read_dir(cpu_dir) else {
        return domains;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !is_cpu_dir_name(&name_str) {
            continue;
        }

        let index3 = entry.path().join("cache/index3");
        let Some(shared_list) = read_trimmed(index3.join("shared_cpu_list")) else {
            continue;
        };

        let size_kb = read_trimmed(index3.join("size")).and_then(|raw| parse_cache_size_kb(&raw));
        let entry_size = domains.entry(shared_list).or_insert(None);
        if let Some(kb) = size_kb
            && entry_size.is_none_or(|existing| kb > existing)
        {
            *entry_size = Some(kb);
        }
    }

    domains
}

fn matching_l3_cache_kb(
    domain_cpus: &str,
    l3_domains: &BTreeMap<String, Option<u64>>,
) -> Option<u64> {
    let target: BTreeSet<u32> = expand_cpu_list(domain_cpus).into_iter().collect();
    if target.is_empty() {
        return None;
    }

    l3_domains
        .iter()
        .filter_map(|(shared_list, size_kb)| {
            let kb = (*size_kb)?;
            expand_cpu_list(shared_list)
                .into_iter()
                .any(|cpu| target.contains(&cpu))
                .then_some(kb)
        })
        .max()
}

fn sort_l3_domains(domains: &mut [(String, Option<u64>)], prefer: PreferMode) {
    domains.sort_by(|(a_cpus, a_size), (b_cpus, b_size)| match prefer {
        PreferMode::Cache => b_size
            .cmp(a_size)
            .then_with(|| first_cpu_id(a_cpus).cmp(&first_cpu_id(b_cpus))),
        PreferMode::Freq => first_cpu_id(a_cpus).cmp(&first_cpu_id(b_cpus)),
    });
}

pub(crate) fn detect_intel_hybrid() -> Option<Topology> {
    let p_cores = read_trimmed("/sys/devices/cpu_core/cpus")?;
    let e_cores = read_trimmed("/sys/devices/cpu_atom/cpus");
    let lpe_cores = read_trimmed("/sys/devices/cpu_lowpower/cpus");

    if e_cores.is_none() && lpe_cores.is_none() {
        return None;
    }

    let l3_domains = collect_l3_domains_from_sysfs();

    let mut domains = vec![CpuDomain {
        label: "P-cores".into(),
        cache_size_kb: matching_l3_cache_kb(&p_cores, &l3_domains),
        cpus: p_cores,
    }];
    if let Some(cpus) = e_cores {
        domains.push(CpuDomain {
            label: "E-cores".into(),
            cache_size_kb: matching_l3_cache_kb(&cpus, &l3_domains),
            cpus,
        });
    }
    if let Some(cpus) = lpe_cores {
        domains.push(CpuDomain {
            label: "LP-E-cores".into(),
            cache_size_kb: matching_l3_cache_kb(&cpus, &l3_domains),
            cpus,
        });
    }

    Some(Topology {
        kind: TopologyKind::IntelHybrid,
        domains,
    })
}

pub(crate) fn detect_l3_domains(prefer: PreferMode) -> Topology {
    let mut sorted: Vec<(String, Option<u64>)> =
        collect_l3_domains_from_sysfs().into_iter().collect();
    sort_l3_domains(&mut sorted, prefer);

    let domains = sorted
        .into_iter()
        .enumerate()
        .map(|(i, (cpus, cache_size_kb))| CpuDomain {
            label: format!("L3 CCX/CCD {i}"),
            cpus,
            cache_size_kb,
        })
        .collect();

    Topology {
        kind: TopologyKind::L3Cache,
        domains,
    }
}

pub(crate) fn detect_topology(prefer: PreferMode) -> Topology {
    detect_intel_hybrid().unwrap_or_else(|| detect_l3_domains(prefer))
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

    #[test]
    fn parses_cache_size_kb() {
        assert_eq!(parse_cache_size_kb("32768K"), Some(32768));
        assert_eq!(parse_cache_size_kb("98304k"), Some(98304));
        assert_eq!(parse_cache_size_kb(" 65536K\n"), Some(65536));
        assert_eq!(parse_cache_size_kb("96M"), Some(98304));
        assert_eq!(parse_cache_size_kb("32m"), Some(32768));
        assert_eq!(parse_cache_size_kb("33554432"), Some(32768));
        assert_eq!(parse_cache_size_kb("33554432B"), Some(32768));
        assert_eq!(parse_cache_size_kb("33554432b"), Some(32768));
        assert_eq!(parse_cache_size_kb("0"), Some(0));
        assert_eq!(parse_cache_size_kb("0K"), Some(0));

        assert_eq!(parse_cache_size_kb(""), None);
        assert_eq!(parse_cache_size_kb("   "), None);
        assert_eq!(parse_cache_size_kb("K"), None);
        assert_eq!(parse_cache_size_kb("M"), None);
        assert_eq!(parse_cache_size_kb("-32K"), None);
        assert_eq!(parse_cache_size_kb("32G"), None);
        assert_eq!(parse_cache_size_kb("abc"), None);
        assert_eq!(parse_cache_size_kb("18446744073709551615M"), None);
    }

    #[test]
    fn formats_cache_size_kb() {
        assert_eq!(format_cache_size_kb(98304), "96 MB");
        assert_eq!(format_cache_size_kb(32768), "32 MB");
        assert_eq!(format_cache_size_kb(1536), "1.5 MB");
        assert_eq!(format_cache_size_kb(1024), "1 MB");
        assert_eq!(format_cache_size_kb(512), "512 KB");
        assert_eq!(format_cache_size_kb(0), "0 KB");

        let with_cache = CpuDomain {
            label: "L3 CCX/CCD 0".into(),
            cpus: "0-7,16-23".into(),
            cache_size_kb: Some(98304),
        };
        let without_cache = CpuDomain {
            label: "LP-E-cores".into(),
            cpus: "16-17".into(),
            cache_size_kb: None,
        };
        assert_eq!(with_cache.format_cache_size().as_deref(), Some("96 MB"));
        assert_eq!(without_cache.format_cache_size(), None);
    }

    #[test]
    fn sorts_l3_domains_by_cache_and_freq() {
        let base = vec![
            ("32-39".to_string(), None),
            ("0-7,16-23".to_string(), Some(32768)),
            ("40-47".to_string(), Some(98304)),
            ("8-15,24-31".to_string(), Some(98304)),
        ];

        let mut by_cache = base.clone();
        sort_l3_domains(&mut by_cache, PreferMode::Cache);
        assert_eq!(
            by_cache,
            vec![
                ("8-15,24-31".to_string(), Some(98304)),
                ("40-47".to_string(), Some(98304)),
                ("0-7,16-23".to_string(), Some(32768)),
                ("32-39".to_string(), None),
            ]
        );

        let mut by_freq = base;
        sort_l3_domains(&mut by_freq, PreferMode::Freq);
        assert_eq!(
            by_freq,
            vec![
                ("0-7,16-23".to_string(), Some(32768)),
                ("8-15,24-31".to_string(), Some(98304)),
                ("32-39".to_string(), None),
                ("40-47".to_string(), Some(98304)),
            ]
        );
    }

    #[test]
    fn matches_intel_hybrid_l3_cache_by_overlap() {
        let mut l3 = BTreeMap::new();
        l3.insert("0-23".to_string(), Some(36864));

        assert_eq!(matching_l3_cache_kb("0-15", &l3), Some(36864));
        assert_eq!(matching_l3_cache_kb("16-23", &l3), Some(36864));
        assert_eq!(matching_l3_cache_kb("24-25", &l3), None);
    }
}
