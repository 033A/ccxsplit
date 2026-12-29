use crate::topology::expand_cpu_list;
use std::process::Command;

pub(crate) fn format_wine_topology(spec: &str) -> Option<String> {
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

pub(crate) fn run_pinned(cpus: &str, proton: bool, cmd: &[String]) -> i32 {
    let mut command = Command::new("taskset");
    command.args(["-c", cpus]).args(cmd);

    if proton && let Some(topo) = format_wine_topology(cpus) {
        println!("Exporting WINE_CPU_TOPOLOGY={topo}");
        command.env("WINE_CPU_TOPOLOGY", topo);
    }

    let status = command.status().expect("Failed to execute taskset");
    status.code().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_wine_topology() {
        assert_eq!(
            format_wine_topology("0-3,8-11"),
            Some("8:0,1,2,3,8,9,10,11".to_string())
        );
    }
}
