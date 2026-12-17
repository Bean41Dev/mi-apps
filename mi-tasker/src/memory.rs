//! Memory and swap, from /proc/meminfo.

use std::collections::VecDeque;

use crate::sampler::push_capped;

/// Byte counts from /proc/meminfo.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Meminfo {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub buffers: u64,
    cached: u64,
    slab_reclaimable: u64,
    pub shared: u64,
    pub dirty: u64,
    pub swap_total: u64,
    swap_free: u64,
    pub committed: u64,
    pub commit_limit: u64,
    /// `vm.overcommit_memory = 2`: the kernel refuses allocations past `commit_limit`.
    pub commit_enforced: bool,
}

impl Meminfo {
    /// What can't be handed out without swapping or killing something; matches `free`'s "used".
    pub fn in_use(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    /// Page cache plus reclaimable kernel slab; matches `free`'s buff/cache minus buffers.
    pub fn cache(&self) -> u64 {
        self.cached + self.slab_reclaimable
    }

    /// Holds data but can be reclaimed on demand: everything available that isn't free.
    pub fn reclaimable(&self) -> u64 {
        self.available.saturating_sub(self.free)
    }

    pub fn swap_used(&self) -> u64 {
        self.swap_total.saturating_sub(self.swap_free)
    }
}

pub fn read() -> Option<Meminfo> {
    let mut m = parse(&std::fs::read_to_string("/proc/meminfo").ok()?);
    m.commit_enforced =
        std::fs::read_to_string("/proc/sys/vm/overcommit_memory").is_ok_and(|s| s.trim() == "2");
    (m.total > 0).then_some(m)
}

fn parse(text: &str) -> Meminfo {
    let mut m = Meminfo::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let field = match key {
            "MemTotal" => &mut m.total,
            "MemFree" => &mut m.free,
            "MemAvailable" => &mut m.available,
            "Buffers" => &mut m.buffers,
            "Cached" => &mut m.cached,
            "SReclaimable" => &mut m.slab_reclaimable,
            "Shmem" => &mut m.shared,
            "Dirty" => &mut m.dirty,
            "SwapTotal" => &mut m.swap_total,
            "SwapFree" => &mut m.swap_free,
            "Committed_AS" => &mut m.committed,
            "CommitLimit" => &mut m.commit_limit,
            _ => continue,
        };
        // Values are in KiB despite the "kB" suffix.
        *field = value
            .split_ascii_whitespace()
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
            * 1024;
    }
    m
}

#[derive(Default)]
pub struct Stats {
    /// In-use fraction of total, oldest first.
    history: VecDeque<f32>,
    pub latest: Option<Meminfo>,
}

impl Stats {
    pub fn history(&self) -> &VecDeque<f32> {
        &self.history
    }

    pub fn push(&mut self, meminfo: Option<Meminfo>) {
        let Some(m) = meminfo else { return };
        push_capped(&mut self.history, m.in_use() as f32 / m.total as f32);
        self.latest = Some(m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meminfo_in_bytes() {
        let text = "MemTotal:       1000 kB\nMemFree:         100 kB\nMemAvailable:    600 kB\n\
                    Buffers:          50 kB\nCached:          300 kB\nSwapCached:        7 kB\n\
                    SReclaimable:     40 kB\nSwapTotal:       200 kB\nSwapFree:        150 kB\n\
                    HugePages_Total:   0\n";
        let m = parse(text);
        assert_eq!(m.total, 1000 * 1024);
        assert_eq!(m.in_use(), 400 * 1024);
        // SwapCached must not be mistaken for Cached.
        assert_eq!(m.cache(), 340 * 1024);
        assert_eq!(m.reclaimable(), 500 * 1024);
        assert_eq!(m.swap_used(), 50 * 1024);
        // In use + reclaimable + free partition the total (the composition bar relies on it).
        assert_eq!(m.in_use() + m.reclaimable() + m.free, m.total);
    }
}
