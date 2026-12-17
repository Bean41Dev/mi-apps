//! CPU facts and live sampling, straight from /proc and /sys.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::sampler::push_capped;

/// Hardware facts that don't change while running.
pub struct Info {
    pub model: String,
    pub sockets: Option<usize>,
    pub cores: Option<usize>,
    pub logical: usize,
    pub max_ghz: Option<f32>,
    /// Total L1, L2, L3 bytes across all cores (L1 = data + instruction).
    pub cache: [Option<u64>; 3],
}

impl Info {
    pub fn read() -> Self {
        let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let (mut model, mut logical, mut phys) = (None, 0, "");
        let (mut sockets, mut cores) = (HashSet::new(), HashSet::new());
        for line in cpuinfo.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "processor" => logical += 1,
                "model name" if model.is_none() => model = Some(value.to_owned()),
                "physical id" => {
                    phys = value;
                    sockets.insert(value);
                }
                "core id" => {
                    cores.insert((phys, value));
                }
                _ => {}
            }
        }
        let count = |n: usize| (n > 0).then_some(n);
        Self {
            model: model.unwrap_or_default(),
            sockets: count(sockets.len()),
            cores: count(cores.len()),
            logical,
            max_ghz: read_khz("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq")
                .map(khz_to_ghz),
            cache: read_cache_totals(),
        }
    }
}

/// Live numbers, refreshed by the sampler thread.
#[derive(Default)]
pub struct Stats {
    /// Utilization in 0..=1, oldest first. Index 0 is the total, then one per logical CPU.
    history: Vec<VecDeque<f32>>,
    pub ghz: Option<f32>,
    pub processes: usize,
    pub threads: usize,
    pub uptime: Duration,
}

impl Stats {
    pub fn total(&self) -> Option<&VecDeque<f32>> {
        self.history.first()
    }

    pub fn per_cpu(&self) -> &[VecDeque<f32>] {
        self.history.get(1..).unwrap_or_default()
    }

    pub fn push(&mut self, s: Sample) {
        self.history.resize_with(s.usage.len(), VecDeque::new);
        for (h, u) in self.history.iter_mut().zip(s.usage) {
            push_capped(h, u);
        }
        (self.ghz, self.processes, self.threads, self.uptime) =
            (s.ghz, s.processes, s.threads, s.uptime);
    }
}

/// One reading, taken without holding the shared lock.
pub struct Sample {
    usage: Vec<f32>,
    ghz: Option<f32>,
    processes: usize,
    threads: usize,
    uptime: Duration,
}

/// Utilization is a delta, so the sampler keeps the previous /proc/stat reading.
pub struct Sampler {
    prev: Vec<(u64, u64)>,
    freq_paths: Vec<PathBuf>,
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            prev: read_times(),
            freq_paths: cpu_dirs()
                .map(|d| d.join("cpufreq/scaling_cur_freq"))
                .collect(),
        }
    }

    pub fn sample(&mut self) -> Sample {
        let cur = read_times();
        let usage = utilization(&self.prev, &cur);
        self.prev = cur;

        let khz: Vec<u64> = self.freq_paths.iter().filter_map(read_khz).collect();
        let ghz = (!khz.is_empty()).then(|| khz_to_ghz(khz.iter().sum::<u64>() / khz.len() as u64));
        Sample {
            usage,
            ghz,
            processes: count_processes(),
            threads: count_threads(),
            uptime: read_uptime(),
        }
    }
}

/// (busy, total) jiffies per `cpu*` line of /proc/stat; the aggregate line comes first.
fn parse_times(stat: &str) -> Vec<(u64, u64)> {
    stat.lines()
        .take_while(|l| l.starts_with("cpu"))
        .map(|l| {
            // user nice system idle iowait irq softirq steal; guest time is already inside user/nice.
            let (mut total, mut idle) = (0, 0);
            for (i, v) in l.split_ascii_whitespace().skip(1).take(8).enumerate() {
                let v: u64 = v.parse().unwrap_or(0);
                total += v;
                if i == 3 || i == 4 {
                    idle += v;
                }
            }
            (total - idle, total)
        })
        .collect()
}

fn read_times() -> Vec<(u64, u64)> {
    parse_times(&fs::read_to_string("/proc/stat").unwrap_or_default())
}

fn utilization(prev: &[(u64, u64)], cur: &[(u64, u64)]) -> Vec<f32> {
    prev.iter()
        .zip(cur)
        .map(|(&(b0, t0), &(b1, t1))| match t1.saturating_sub(t0) {
            0 => 0.0,
            dt => (b1.saturating_sub(b0) as f32 / dt as f32).min(1.0),
        })
        .collect()
}

fn count_processes() -> usize {
    fs::read_dir("/proc").map_or(0, |dir| {
        dir.flatten()
            .filter(|e| {
                e.file_name()
                    .as_encoded_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_digit)
            })
            .count()
    })
}

/// 4th field of /proc/loadavg is "running/total" scheduling entities, i.e. threads.
fn count_threads() -> usize {
    fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| {
            s.split_ascii_whitespace()
                .nth(3)?
                .split_once('/')?
                .1
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

fn read_uptime() -> Duration {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_ascii_whitespace().next()?.parse().ok())
        .map_or(Duration::ZERO, Duration::from_secs_f64)
}

fn cpu_dirs() -> impl Iterator<Item = PathBuf> {
    fs::read_dir("/sys/devices/system/cpu")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let digits = name.to_str()?.strip_prefix("cpu")?;
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| e.path())
        })
}

/// Sums each distinct cache instance once; caches shared by several CPUs appear under each of them.
fn read_cache_totals() -> [Option<u64>; 3] {
    let mut seen = HashSet::new();
    let mut totals = [None; 3];
    for cache in cpu_dirs().flat_map(|d| {
        fs::read_dir(d.join("cache"))
            .into_iter()
            .flatten()
            .flatten()
    }) {
        let read = |f: &str| fs::read_to_string(cache.path().join(f)).map(|s| s.trim().to_owned());
        let (Ok(level), Ok(kind), Ok(size), Ok(shared)) = (
            read("level"),
            read("type"),
            read("size"),
            read("shared_cpu_list"),
        ) else {
            continue;
        };
        let (Ok(level @ 1..=3), Some(bytes)) = (level.parse::<usize>(), parse_size(&size)) else {
            continue;
        };
        if seen.insert((level, kind, shared)) {
            *totals[level - 1].get_or_insert(0) += bytes;
        }
    }
    totals
}

/// sysfs cache sizes look like "32K" or "32768K".
fn parse_size(s: &str) -> Option<u64> {
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let mult = match unit {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        _ => return None,
    };
    Some(num.parse::<u64>().ok()? * mult)
}

fn read_khz(path: impl AsRef<std::path::Path>) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn khz_to_ghz(khz: u64) -> f32 {
    khz as f32 / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utilization_from_two_stat_snapshots() {
        let before = "cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\nintr 1 2 3\n";
        // total: +100 busy, +100 idle(+iowait) -> 50%; cpu0: +100 busy, +0 idle -> 100%
        let after =
            "cpu  150 0 150 750 150 0 0 0 0 0\ncpu0 100 0 100 400 0 0 0 0 0 0\nintr 1 2 3\n";
        let u = utilization(&parse_times(before), &parse_times(after));
        assert_eq!(u, vec![0.5, 1.0]);
        // No time passed (e.g. identical reads) must not divide by zero.
        assert_eq!(
            utilization(&parse_times(before), &parse_times(before)),
            vec![0.0, 0.0]
        );
    }

    #[test]
    fn cache_size_units() {
        assert_eq!(parse_size("32K"), Some(32 * 1024));
        assert_eq!(parse_size("32768K"), Some(32 * 1024 * 1024));
        assert_eq!(parse_size("1M"), Some(1 << 20));
        assert_eq!(parse_size("12G"), None);
    }

    #[test]
    fn history_is_capped() {
        use crate::sampler::HISTORY;
        let mut s = Stats::default();
        for i in 0..HISTORY + 5 {
            s.push(Sample {
                usage: vec![i as f32, 0.0],
                ghz: None,
                processes: 0,
                threads: 0,
                uptime: Duration::ZERO,
            });
        }
        let total = s.total().unwrap();
        assert_eq!(total.len(), HISTORY);
        assert_eq!(total.front(), Some(&5.0));
        assert_eq!(s.per_cpu().len(), 1);
    }
}
