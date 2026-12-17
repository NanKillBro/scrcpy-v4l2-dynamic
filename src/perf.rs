use anyhow::{bail, Context, Result};
use log::{info, warn};
use std::fs;
use std::mem;
use std::path::Path;

const INTEL_ATOM_CPUS_PATH: &str = "/sys/devices/cpu_atom/cpus";

#[derive(Debug, Clone)]
pub struct AppliedPerf {
    pub nice_applied: Option<i32>,
    pub affinity_applied: String,
}

/// Parses Linux sysfs CPU list syntax such as `"8-15"`, `"0,2,4-7"`, or `"0-3,8-11"`.
pub fn parse_cpu_list(spec: &str) -> Result<Vec<usize>> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        bail!("empty CPU list");
    }
    let mut cpus = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-') {
            let start: usize = start_s
                .trim()
                .parse()
                .with_context(|| format!("invalid CPU range start in '{part}'"))?;
            let end: usize = end_s
                .trim()
                .parse()
                .with_context(|| format!("invalid CPU range end in '{part}'"))?;
            if start > end {
                bail!("invalid reversed CPU range '{part}'");
            }
            for c in start..=end {
                if !cpus.contains(&c) {
                    cpus.push(c);
                }
            }
        } else {
            let c: usize = part
                .parse()
                .with_context(|| format!("invalid CPU index '{part}'"))?;
            if !cpus.contains(&c) {
                cpus.push(c);
            }
        }
    }
    if cpus.is_empty() {
        bail!("CPU list '{spec}' resolved to zero CPUs");
    }
    cpus.sort_unstable();
    Ok(cpus)
}

pub fn detect_e_cores() -> Option<Vec<usize>> {
    detect_e_cores_from(Path::new(INTEL_ATOM_CPUS_PATH))
}

fn detect_e_cores_from(path: &Path) -> Option<Vec<usize>> {
    let raw = fs::read_to_string(path).ok()?;
    parse_cpu_list(&raw).ok()
}

pub fn apply_process_performance(nice: i32, cpu_affinity: &str) -> AppliedPerf {
    let nice_applied = match apply_nice(nice) {
        Ok(()) => {
            info!("Applied process nice level: {nice}");
            Some(nice)
        }
        Err(err) => {
            warn!("Could not set nice={nice}: {err} (continuing with default priority)");
            None
        }
    };

    let mode = cpu_affinity.trim();
    if mode.is_empty() || mode.eq_ignore_ascii_case("all") {
        return AppliedPerf {
            nice_applied,
            affinity_applied: "all".to_string(),
        };
    }

    let (label, cpus) = if mode.eq_ignore_ascii_case("e-cores") {
        match detect_e_cores() {
            Some(list) => ("e-cores".to_string(), list),
            None => {
                info!(
                    "Hybrid Intel E-cores not detected ({INTEL_ATOM_CPUS_PATH} absent); using all CPUs"
                );
                return AppliedPerf {
                    nice_applied,
                    affinity_applied: "all (e-cores unavailable)".to_string(),
                };
            }
        }
    } else {
        match parse_cpu_list(mode) {
            Ok(list) => (mode.to_string(), list),
            Err(err) => {
                warn!("Invalid cpu_affinity '{mode}': {err}; using all CPUs");
                return AppliedPerf {
                    nice_applied,
                    affinity_applied: "all (invalid spec)".to_string(),
                };
            }
        }
    };

    match apply_cpu_affinity(&cpus) {
        Ok(()) => {
            info!("Pinned daemon & child processes to CPUs {cpus:?} ({label})");
            AppliedPerf {
                nice_applied,
                affinity_applied: format!("{label} ({})", format_cpu_list(&cpus)),
            }
        }
        Err(err) => {
            warn!("Failed to apply CPU affinity {cpus:?}: {err}; using all CPUs");
            AppliedPerf {
                nice_applied,
                affinity_applied: "all (affinity failed)".to_string(),
            }
        }
    }
}

pub fn apply_nice(nice: i32) -> Result<()> {
    // SAFETY: setpriority on current process (who = 0) is thread/process-safe on Linux.
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        bail!("setpriority({nice}) failed: {err}");
    }
    Ok(())
}

pub fn apply_cpu_affinity(cpus: &[usize]) -> Result<()> {
    // SAFETY: zero-initialized cpu_set_t populated via CPU_SET and passed to sched_setaffinity.
    unsafe {
        let mut set: libc::cpu_set_t = mem::zeroed();
        libc::CPU_ZERO(&mut set);
        for &cpu in cpus {
            if cpu >= libc::CPU_SETSIZE as usize {
                bail!("CPU index {cpu} exceeds CPU_SETSIZE");
            }
            libc::CPU_SET(cpu, &mut set);
        }
        let rc = libc::sched_setaffinity(0, mem::size_of::<libc::cpu_set_t>(), &set);
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            bail!("sched_setaffinity failed: {err}");
        }
    }
    Ok(())
}

pub fn format_cpu_list(cpus: &[usize]) -> String {
    if cpus.is_empty() {
        return "all".to_string();
    }
    let mut parts = Vec::new();
    let mut start = cpus[0];
    let mut prev = cpus[0];
    for &c in &cpus[1..] {
        if c == prev + 1 {
            prev = c;
        } else {
            if start == prev {
                parts.push(format!("{start}"));
            } else {
                parts.push(format!("{start}-{prev}"));
            }
            start = c;
            prev = c;
        }
    }
    if start == prev {
        parts.push(format!("{start}"));
    } else {
        parts.push(format!("{start}-{prev}"));
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ranges_and_singles() {
        assert_eq!(parse_cpu_list("8-15").unwrap(), vec![8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(parse_cpu_list("0, 2-4, 7").unwrap(), vec![0, 2, 3, 4, 7]);
        assert!(parse_cpu_list("5-2").is_err());
        assert!(parse_cpu_list("").is_err());
    }

    #[test]
    fn formats_compact_cpu_ranges() {
        assert_eq!(format_cpu_list(&[8, 9, 10, 11, 12, 13, 14, 15]), "8-15");
        assert_eq!(format_cpu_list(&[0, 2, 3, 4, 7]), "0,2-4,7");
    }
}
