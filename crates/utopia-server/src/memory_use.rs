//! Container memory, read from cgroup v2, for the job worker's gate before a claim. If it cannot be read there is no gate: laptops and compose behave as before.

use utopia_store::jobs::MemoryUse;

/// Working set = `memory.current` minus `inactive_file` in `memory.stat`; this is the number Kubernetes kills by.
/// Returns `None` when `memory.max` is `max` (no limit) or does not read as a number
pub fn parse(memory_max: &str, memory_current: &str, memory_stat: &str) -> Option<MemoryUse> {
    let limit_bytes = memory_max.trim().parse::<u64>().ok()?;
    let current = memory_current.trim().parse::<u64>().ok()?;
    let inactive_file = memory_stat
        .lines()
        .filter_map(|line| line.strip_prefix("inactive_file "))
        .find_map(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    Some(MemoryUse {
        working_set_bytes: current.saturating_sub(inactive_file),
        limit_bytes,
    })
}

pub fn read() -> Option<MemoryUse> {
    parse(
        &std::fs::read_to_string("/sys/fs/cgroup/memory.max").ok()?,
        &std::fs::read_to_string("/sys/fs/cgroup/memory.current").ok()?,
        &std::fs::read_to_string("/sys/fs/cgroup/memory.stat").ok()?,
    )
}

#[cfg(test)]
#[path = "memory_use_tests.rs"]
mod memory_use_tests;
