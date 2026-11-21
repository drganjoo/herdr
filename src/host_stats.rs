//! Host process facts: which process started which (for PID lookup) and a
//! periodic CPU/memory sample for the sidebar gauge.
//!
//! Sampling runs on its own thread; readers only take the latest sample, so
//! nothing here touches the render path beyond a lock and a clone.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sysinfo::{
    CpuRefreshKind, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind,
    System,
};

/// Guards against parent cycles reported by a racing process table.
const MAX_ANCESTRY: usize = 64;
/// How many processes each top list keeps.
pub(crate) const TOP_PROCESSES: usize = 3;

/// `pid` followed by its parent, grandparent and so on, or empty when no such
/// process exists.
pub(crate) fn process_ancestry(pid: u32) -> Vec<u32> {
    let Ok(mut system) = System::new() else {
        return Vec::new();
    };
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut chain = Vec::new();
    let mut current = Some(Pid::from_u32(pid));
    while let Some(next) = current {
        let Some(process) = system.process(next) else {
            break;
        };
        let value = next.as_u32();
        if chain.contains(&value) || chain.len() >= MAX_ANCESTRY {
            break;
        }
        chain.push(value);
        current = process.parent();
    }
    chain
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProcessUsage {
    pub(crate) name: String,
    /// Percent of the whole machine (all cores), 0–100.
    pub(crate) cpu_percent: f32,
    pub(crate) memory_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct HostStats {
    /// Whole-machine CPU use, 0–100.
    pub(crate) cpu_percent: f32,
    pub(crate) memory_used: u64,
    pub(crate) memory_total: u64,
    pub(crate) top_cpu: Vec<ProcessUsage>,
    pub(crate) top_memory: Vec<ProcessUsage>,
}

/// Background sampler. Dropping the last handle stops the thread at its next
/// tick.
/// The newest sample and a counter that changes with every sample.
type Latest = Arc<Mutex<(u64, Option<HostStats>)>>;

#[derive(Clone)]
pub(crate) struct HostStatsSampler {
    latest: Latest,
}

impl std::fmt::Debug for HostStatsSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostStatsSampler").finish_non_exhaustive()
    }
}

impl HostStatsSampler {
    pub(crate) fn start(interval: Duration) -> Self {
        let latest: Latest = Arc::new(Mutex::new((0, None)));
        let weak = Arc::downgrade(&latest);
        let spawned = std::thread::Builder::new()
            .name("herdr-host-stats".into())
            .spawn(move || {
                let Ok(mut system) = System::new_with_specifics(
                    RefreshKind::nothing()
                        .with_cpu(CpuRefreshKind::nothing().with_usage())
                        .with_memory(MemoryRefreshKind::nothing().with_ram()),
                ) else {
                    return;
                };
                let kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
                // CPU use is a delta; the first refresh only sets the baseline.
                system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
                loop {
                    std::thread::sleep(interval);
                    let Some(latest) = weak.upgrade() else {
                        return;
                    };
                    system.refresh_cpu_usage();
                    system.refresh_memory();
                    system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
                    let stats = sample(&system);
                    let mut slot = latest.lock().unwrap_or_else(|err| err.into_inner());
                    slot.0 = slot.0.wrapping_add(1);
                    slot.1 = Some(stats);
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "failed to start the host stats sampler");
        }
        Self { latest }
    }

    /// The newest sample with its sequence number.
    pub(crate) fn latest(&self) -> (u64, Option<HostStats>) {
        self.latest
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

fn sample(system: &System) -> HostStats {
    let cores = system.cpus().len().max(1) as f32;
    let processes = system
        .processes()
        .values()
        // The idle pseudo-process is not a consumer.
        .filter(|process| process.pid().as_u32() != 0)
        .map(|process| ProcessUsage {
            name: process_display_name(&process.name().to_string_lossy()),
            cpu_percent: process.cpu_usage() / cores,
            memory_bytes: process.memory(),
        })
        .collect::<Vec<_>>();
    HostStats {
        cpu_percent: system.global_cpu_usage(),
        memory_used: system.used_memory(),
        memory_total: system.total_memory(),
        top_cpu: top_by(&processes, |process| process.cpu_percent),
        top_memory: top_by(&processes, |process| process.memory_bytes as f32),
    }
}

/// The heaviest processes by `key`, merging processes that share a name
/// (browsers and language servers run many).
fn top_by(processes: &[ProcessUsage], key: impl Fn(&ProcessUsage) -> f32) -> Vec<ProcessUsage> {
    let mut merged: Vec<ProcessUsage> = Vec::new();
    for process in processes {
        match merged.iter_mut().find(|entry| entry.name == process.name) {
            Some(entry) => {
                entry.cpu_percent += process.cpu_percent;
                entry.memory_bytes += process.memory_bytes;
            }
            None => merged.push(process.clone()),
        }
    }
    merged.sort_by(|a, b| key(b).total_cmp(&key(a)));
    merged.truncate(TOP_PROCESSES);
    merged
}

fn process_display_name(name: &str) -> String {
    let name = name.strip_suffix(".exe").unwrap_or(name);
    name.strip_suffix(".EXE").unwrap_or(name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(name: &str, cpu: f32, memory: u64) -> ProcessUsage {
        ProcessUsage {
            name: name.into(),
            cpu_percent: cpu,
            memory_bytes: memory,
        }
    }

    #[test]
    fn top_lists_merge_same_named_processes_and_keep_three() {
        let processes = [
            usage("chrome", 2.0, 300),
            usage("chrome", 3.0, 400),
            usage("claude", 4.0, 100),
            usage("cargo", 1.0, 50),
            usage("node", 0.5, 600),
        ];
        let cpu = top_by(&processes, |process| process.cpu_percent);
        assert_eq!(
            cpu.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["chrome", "claude", "cargo"]
        );
        assert_eq!(cpu[0].cpu_percent, 5.0);
        let memory = top_by(&processes, |process| process.memory_bytes as f32);
        assert_eq!(
            memory.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["chrome", "node", "claude"]
        );
    }

    #[test]
    fn ancestry_starts_at_the_process_and_reaches_its_parent() {
        let me = std::process::id();
        let chain = process_ancestry(me);
        assert_eq!(chain.first(), Some(&me));
        assert!(chain.len() >= 2, "{chain:?}");
        assert!(process_ancestry(u32::MAX - 7).is_empty());
    }

    #[test]
    fn executable_suffixes_are_dropped_from_names() {
        assert_eq!(process_display_name("claude.exe"), "claude");
        assert_eq!(process_display_name("cargo"), "cargo");
    }
}
