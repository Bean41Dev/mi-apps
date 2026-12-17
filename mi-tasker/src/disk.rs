//! Physical disks: activity from /proc/diskstats, facts from /sys/block, mounts from /proc/mounts,
//! space from statvfs.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::sampler::push_capped;

/// /proc/diskstats counts in 512-byte sectors regardless of the device's sector size.
const SECTOR: f32 = 512.0;

pub struct Info {
    /// Kernel name, e.g. `nvme0n1`, `sda`.
    pub name: String,
    pub model: String,
    pub kind: &'static str,
    pub capacity: u64,
    /// Mount points of filesystems on this disk, including through LUKS/LVM.
    pub mounts: Vec<String>,
    /// (free, size) bytes summed over the disk's mounted filesystems; None if nothing is mounted.
    /// Free is what unprivileged users can still write (root-reserved blocks excluded), as `df` reports.
    pub space: Option<(u64, u64)>,
}

impl Info {
    fn read(name: &str, mounts: &mut HashMap<String, DiskMounts>) -> Self {
        let sys = Path::new("/sys/block").join(name);
        let read = |f: &str| {
            fs::read_to_string(sys.join(f))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        };
        let kind = if read("removable") == "1" {
            "Removable"
        } else if name.starts_with("nvme") {
            "NVMe SSD"
        } else if read("queue/rotational") == "1" {
            "HDD"
        } else {
            "SSD"
        };
        let m = mounts.remove(name).unwrap_or_default();
        Self {
            name: name.to_owned(),
            model: read("device/model"),
            kind,
            capacity: read("size").parse::<u64>().unwrap_or(0) * SECTOR as u64,
            space: filesystem_space(&m.filesystems),
            mounts: m.points,
        }
    }
}

pub struct Disk {
    pub info: Info,
    /// Bytes per second.
    read: VecDeque<f32>,
    write: VecDeque<f32>,
    /// read + write.
    total: VecDeque<f32>,
    /// Average time per completed request in the last interval.
    pub response_ms: Option<f32>,
}

impl Disk {
    pub fn total(&self) -> &VecDeque<f32> {
        &self.total
    }

    pub fn read(&self) -> &VecDeque<f32> {
        &self.read
    }

    pub fn write(&self) -> &VecDeque<f32> {
        &self.write
    }
}

#[derive(Default)]
pub struct Stats {
    /// Sorted by kernel name; follows hotplug.
    pub disks: Vec<Disk>,
}

impl Stats {
    pub fn push(&mut self, sample: Sample) {
        let mut old: HashMap<_, _> = self
            .disks
            .drain(..)
            .map(|d| (d.info.name.clone(), d))
            .collect();
        for s in sample.disks {
            let mut disk = match old.remove(&s.info.name) {
                Some(disk) => Disk {
                    info: s.info,
                    ..disk
                },
                None => Disk {
                    info: s.info,
                    read: VecDeque::new(),
                    write: VecDeque::new(),
                    total: VecDeque::new(),
                    response_ms: None,
                },
            };
            if let Some(r) = s.rates {
                push_capped(&mut disk.read, r.read);
                push_capped(&mut disk.write, r.write);
                push_capped(&mut disk.total, r.read + r.write);
                disk.response_ms = r.response_ms;
            }
            self.disks.push(disk);
        }
    }
}

pub struct Sample {
    disks: Vec<DiskSample>,
}

struct DiskSample {
    info: Info,
    /// None the first time a disk is seen: rates need two readings.
    rates: Option<Rates>,
}

#[derive(Debug, PartialEq)]
struct Rates {
    read: f32,
    write: f32,
    response_ms: Option<f32>,
}

#[derive(Clone, Copy, Default)]
struct Counters {
    ios: u64,
    io_ms: u64,
    read_sectors: u64,
    write_sectors: u64,
}

pub struct Sampler {
    prev: HashMap<String, Counters>,
    at: Instant,
}

impl Sampler {
    /// The first `sample` lists the disks without rates and sets the baseline for the next one.
    pub fn new() -> Self {
        Self {
            prev: HashMap::new(),
            at: Instant::now(),
        }
    }

    pub fn sample(&mut self) -> Sample {
        let elapsed = std::mem::replace(&mut self.at, Instant::now())
            .elapsed()
            .as_secs_f32();
        let counters = read_diskstats();
        let mut mounts = read_mounts();
        let disks = physical_disks()
            .into_iter()
            .map(|name| DiskSample {
                rates: counters
                    .get(&name)
                    .zip(self.prev.get(&name))
                    .map(|(c, p)| rates(p, c, elapsed)),
                info: Info::read(&name, &mut mounts),
            })
            .collect();
        self.prev = counters;
        Sample { disks }
    }
}

fn rates(prev: &Counters, cur: &Counters, secs: f32) -> Rates {
    let d = |f: fn(&Counters) -> u64| f(cur).saturating_sub(f(prev)) as f32;
    let ios = d(|c| c.ios);
    Rates {
        read: d(|c| c.read_sectors) * SECTOR / secs,
        write: d(|c| c.write_sectors) * SECTOR / secs,
        response_ms: Some(if ios > 0.0 { d(|c| c.io_ms) / ios } else { 0.0 }),
    }
}

fn parse_diskstats(text: &str) -> HashMap<String, Counters> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_ascii_whitespace().skip(2);
            let name = f.next()?.to_owned();
            // reads, reads merged, sectors read, ms reading, writes, writes merged, sectors written, ms writing
            let v: Vec<u64> = f.take(8).map(|x| x.parse().unwrap_or(0)).collect();
            let &[
                reads,
                _,
                read_sectors,
                read_ms,
                writes,
                _,
                write_sectors,
                write_ms,
            ] = v.as_slice()
            else {
                return None;
            };
            Some((
                name,
                Counters {
                    ios: reads + writes,
                    io_ms: read_ms + write_ms,
                    read_sectors,
                    write_sectors,
                },
            ))
        })
        .collect()
}

fn read_diskstats() -> HashMap<String, Counters> {
    parse_diskstats(&fs::read_to_string("/proc/diskstats").unwrap_or_default())
}

/// Real hardware only: loop, zram, dm-* and friends have no `device` link. Empty card readers have size 0.
fn physical_disks() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir("/sys/block")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let p = e.path();
            p.join("device").exists()
                && fs::read_to_string(p.join("size")).is_ok_and(|s| s.trim() != "0")
        })
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

#[derive(Default)]
struct DiskMounts {
    points: Vec<String>,
    /// One mount point per mounted block device. Btrfs subvolumes and bind mounts repeat a
    /// device, and counting its space once per mount would inflate the total.
    filesystems: HashMap<String, String>,
}

/// Disk name -> what is mounted from it.
fn read_mounts() -> HashMap<String, DiskMounts> {
    let mut by_disk: HashMap<String, DiskMounts> = HashMap::new();
    let text = fs::read_to_string("/proc/mounts").unwrap_or_default();
    for line in text.lines() {
        let mut f = line.split_ascii_whitespace();
        let (Some(source), Some(target)) = (f.next(), f.next()) else {
            continue;
        };
        if !source.starts_with("/dev/") {
            continue;
        }
        // /dev/mapper/x and /dev/disk/by-* are symlinks to the real node (dm-0, nvme0n1p2…).
        let Some(dev) = fs::canonicalize(source)
            .ok()
            .and_then(|p| Some(p.file_name()?.to_str()?.to_owned()))
        else {
            continue;
        };
        let mut disks = Vec::new();
        owning_disks(&dev, &mut disks);
        let target = unescape_mount(target);
        for disk in disks {
            let m = by_disk.entry(disk).or_default();
            if !m.points.contains(&target) {
                m.points.push(target.clone());
            }
            m.filesystems
                .entry(dev.clone())
                .or_insert_with(|| target.clone());
        }
    }
    by_disk
}

fn filesystem_space(filesystems: &HashMap<String, String>) -> Option<(u64, u64)> {
    filesystems
        .values()
        .filter_map(|mount| rustix::fs::statvfs(mount.as_str()).ok())
        .map(|s| (s.f_bavail * s.f_frsize, s.f_blocks * s.f_frsize))
        .reduce(|(f1, s1), (f2, s2)| (f1 + f2, s1 + s2))
}

/// Walks partitions up to their disk and device-mapper (LUKS, LVM) down to what it sits on.
fn owning_disks(dev: &str, out: &mut Vec<String>) {
    let sys = Path::new("/sys/class/block").join(dev);
    let slaves: Vec<_> = fs::read_dir(sys.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    if !slaves.is_empty() {
        for s in slaves {
            if let Some(name) = s.file_name().to_str() {
                owning_disks(name, out);
            }
        }
    } else if sys.join("partition").exists() {
        // /sys/class/block/nvme0n1p2 -> …/nvme0n1/nvme0n1p2
        if let Some(disk) = fs::canonicalize(&sys)
            .ok()
            .and_then(|p| Some(p.parent()?.file_name()?.to_str()?.to_owned()))
        {
            out.push(disk);
        }
    } else {
        out.push(dev.to_owned());
    }
}

/// /proc/mounts escapes space, tab, newline and backslash as `\ooo` octal.
fn unescape_mount(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .and_then(|o| u8::from_str_radix(std::str::from_utf8(o).ok()?, 8).ok());
        match (b[i], octal) {
            (b'\\', Some(byte)) => {
                out.push(byte);
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_from_two_diskstats_readings() {
        let a = " 259 0 nvme0n1 100 0 2000 50 100 0 4000 150 0 300 0 0 0 0 0 0 0\n 7 0 loop0 1 2\n";
        // +10 reads / +10 writes taking 40 ms total; +2048 sectors read, +4096 written
        let b = " 259 0 nvme0n1 110 0 4048 70 110 0 8096 170 0 800 0 0 0 0 0 0 0\n";
        let (a, b) = (parse_diskstats(a), parse_diskstats(b));
        assert!(!a.contains_key("loop0"), "short lines are skipped");
        let r = rates(&a["nvme0n1"], &b["nvme0n1"], 2.0);
        assert_eq!(
            r,
            Rates {
                read: 524_288.0,
                write: 1_048_576.0,
                response_ms: Some(2.0)
            }
        );
        // Idle interval: no requests means 0 ms, not NaN.
        assert_eq!(
            rates(&b["nvme0n1"], &b["nvme0n1"], 1.0).response_ms,
            Some(0.0)
        );
    }

    #[test]
    fn mount_points_are_unescaped() {
        assert_eq!(
            unescape_mount("/run/media/alice/My\\040Drive"),
            "/run/media/alice/My Drive"
        );
        assert_eq!(unescape_mount("/a\\134b"), "/a\\b");
        assert_eq!(unescape_mount("/plain"), "/plain");
        assert_eq!(unescape_mount("/trailing\\04"), "/trailing\\04");
    }
}
