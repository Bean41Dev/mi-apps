//! Per-process CPU, memory and disk from /proc/<pid>/{stat,io}.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Process {
    pub pid: u32,
    pub name: Arc<str>,
    pub user: Arc<str>,
    /// Share of the whole machine (all cores), 0..=1.
    pub cpu: f32,
    /// Proportional set size (shared pages split between their users, so app totals add up);
    /// resident set size for other users' processes, whose PSS the kernel won't reveal.
    pub memory: u64,
    /// Read + write bytes/s; None when /proc/<pid>/io isn't readable (other users' processes).
    pub disk: Option<f32>,
    /// Arguments joined by spaces, as of when the process was first seen; empty for zombies.
    pub cmdline: Arc<str>,
}

#[derive(Default)]
pub struct Stats {
    pub list: Vec<Process>,
}

impl Stats {
    pub fn push(&mut self, list: Vec<Process>) {
        self.list = list;
    }
}

/// What the next sample needs from this one; keyed by pid and checked against start time,
/// because pids get reused.
struct Prev {
    start: u64,
    cpu_ticks: u64,
    io_bytes: Option<u64>,
    name: Arc<str>,
    cmdline: Arc<str>,
    pss: Pss,
}

#[derive(Clone, Copy)]
enum Pss {
    /// Not read yet: nobody has looked at the process list since the process appeared.
    Unread,
    /// The kernel won't reveal it (other users' processes); not asked again.
    Refused,
    Bytes(u64),
}

/// PSS walks every mapping of a process (~150 ms for all processes here), so each process is
/// re-read only every this many samples, staggered by pid to spread the cost.
pub const PSS_EVERY: u64 = 10;

pub struct Sampler {
    prev: HashMap<u32, Prev>,
    at: Instant,
    ticks: u64,
    users: HashMap<u32, Arc<str>>,
    /// Clock ticks per second of all cores together.
    machine_ticks: f32,
    page_size: u64,
}

impl Sampler {
    pub fn new() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Self {
            prev: HashMap::new(),
            at: Instant::now(),
            ticks: 0,
            users: read_users(),
            machine_ticks: (rustix::param::clock_ticks_per_second() as usize * cores) as f32,
            page_size: rustix::param::page_size() as u64,
        }
    }

    /// `refresh_pss`: whether anyone is looking at per-process memory. PSS is the costly part of a
    /// scan, so while nobody is, it's neither read for new processes nor refreshed.
    pub fn sample(&mut self, refresh_pss: bool) -> Vec<Process> {
        let secs = std::mem::replace(&mut self.at, Instant::now())
            .elapsed()
            .as_secs_f32();
        self.ticks += 1;
        let mut next = HashMap::with_capacity(self.prev.len());
        let mut list = Vec::with_capacity(self.prev.len());

        for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let dir = entry.path();
            // The process may exit between listing and reading; skip it then.
            let Ok(stat_text) = fs::read_to_string(dir.join("stat")) else {
                continue;
            };
            let Some(stat) = parse_stat(&stat_text) else {
                continue;
            };
            // Kernel threads (children of kthreadd) aren't programs; hide them like top/htop do.
            if pid == 2 || stat.ppid == 2 {
                continue;
            }
            let uid = entry.metadata().map_or(0, |m| m.uid());
            let io_bytes = read_io(&dir).map(|(read, written)| read + written);

            let prev = self.prev.remove(&pid).filter(|p| p.start == stat.start);
            let cpu_ticks = stat.utime + stat.stime;
            let cpu = prev.as_ref().map_or(0.0, |p| {
                (cpu_ticks.saturating_sub(p.cpu_ticks) as f32 / (secs * self.machine_ticks))
                    .min(1.0)
            });
            let disk = match (&prev, io_bytes) {
                (
                    Some(Prev {
                        io_bytes: Some(before),
                        ..
                    }),
                    Some(now),
                ) => Some(now.saturating_sub(*before) as f32 / secs),
                (None, Some(_)) => Some(0.0),
                _ => None,
            };
            let pss = match prev.as_ref().map_or(Pss::Unread, |p| p.pss) {
                Pss::Unread if refresh_pss => read_pss(&dir),
                Pss::Bytes(_)
                    if refresh_pss && (self.ticks + u64::from(pid)).is_multiple_of(PSS_EVERY) =>
                {
                    read_pss(&dir)
                }
                known => known,
            };
            // Read cmdline once per process: it's an extra file per process and rarely changes.
            let (name, cmdline) = match prev {
                Some(p) => (p.name, p.cmdline),
                None => {
                    let (argv0, cmdline) =
                        parse_cmdline(&fs::read(dir.join("cmdline")).unwrap_or_default());
                    (display_name(stat.comm, &argv0), cmdline.into())
                }
            };
            let user = self
                .users
                .entry(uid)
                .or_insert_with(|| uid.to_string().into())
                .clone();

            list.push(Process {
                pid,
                name: name.clone(),
                user,
                cpu,
                memory: match pss {
                    Pss::Bytes(b) => b,
                    Pss::Unread | Pss::Refused => stat.rss_pages * self.page_size,
                },
                disk,
                cmdline: cmdline.clone(),
            });
            next.insert(
                pid,
                Prev {
                    start: stat.start,
                    cpu_ticks,
                    io_bytes,
                    name,
                    cmdline,
                    pss,
                },
            );
        }
        self.prev = next;
        list
    }
}

struct Stat<'a> {
    comm: &'a str,
    state: char,
    ppid: u32,
    utime: u64,
    stime: u64,
    nice: i64,
    threads: u64,
    /// Clock ticks after boot.
    start: u64,
    rss_pages: u64,
}

/// `/proc/<pid>/stat`: `pid (comm) state ppid …`. comm may itself contain spaces and parentheses,
/// so split at the last `)`.
fn parse_stat(text: &str) -> Option<Stat<'_>> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?;
    // Fields after ")" start at field 3 (state); field N is at index N - 3.
    let f: Vec<&str> = text.get(close + 1..)?.split_ascii_whitespace().collect();
    let num = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some(Stat {
        comm,
        state: f.first()?.chars().next()?,
        ppid: num(1)? as u32,
        utime: num(11)?,
        stime: num(12)?,
        nice: f.get(16)?.parse().ok()?,
        threads: num(17)?,
        start: num(19)?,
        rss_pages: num(21)?,
    })
}

/// Everything the details pane shows; read on demand for one process.
pub struct Details {
    pub ppid: u32,
    pub parent: Option<String>,
    pub state: &'static str,
    pub threads: u64,
    pub nice: i64,
    /// Unix time.
    pub started: Option<u64>,
    pub cpu_time: Duration,
    /// None when not ours to read (other users' processes).
    pub exe: Option<String>,
    pub cwd: Option<String>,
    /// Current, unlike the cached one in `Process`.
    pub cmdline: String,
    pub rss: u64,
    pub pss: Option<u64>,
    pub swap: Option<u64>,
    /// Bytes read and written since start.
    pub io: Option<(u64, u64)>,
}

pub fn details(pid: u32) -> Option<Details> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let text = fs::read_to_string(dir.join("stat")).ok()?;
    let stat = parse_stat(&text)?;
    let ticks = rustix::param::clock_ticks_per_second();
    let link = |f: &str| {
        fs::read_link(dir.join(f))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    };
    let status = fs::read_to_string(dir.join("status")).unwrap_or_default();
    Some(Details {
        ppid: stat.ppid,
        parent: fs::read_to_string(format!("/proc/{}/comm", stat.ppid))
            .ok()
            .map(|s| s.trim().to_owned()),
        state: match stat.state {
            'R' => "Running",
            'S' => "Sleeping",
            'D' => "Waiting on I/O",
            'Z' => "Zombie (exited, not reaped)",
            'T' => "Stopped",
            't' => "Stopped by debugger",
            'I' => "Idle",
            _ => "Unknown",
        },
        threads: stat.threads,
        nice: stat.nice,
        started: boot_time().map(|boot| boot + stat.start / ticks),
        cpu_time: Duration::from_secs((stat.utime + stat.stime) / ticks),
        exe: link("exe"),
        cwd: link("cwd"),
        cmdline: parse_cmdline(&fs::read(dir.join("cmdline")).unwrap_or_default()).1,
        rss: stat.rss_pages * rustix::param::page_size() as u64,
        pss: match read_pss(&dir) {
            Pss::Bytes(b) => Some(b),
            _ => None,
        },
        swap: status_kb(&status, "VmSwap:"),
        io: read_io(&dir),
    })
}

/// Path of the running program. None for other users' processes, which the kernel hides.
/// A program replaced on disk since it started (e.g. by an update) reads as `… (deleted)`;
/// its folder is still the useful answer.
pub fn exe_path(pid: u32) -> Option<PathBuf> {
    let path = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    match path.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(live) => Some(PathBuf::from(live)),
        None => Some(path),
    }
}

/// `btime` from /proc/stat: when the system booted, in Unix time.
fn boot_time() -> Option<u64> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

/// `VmSwap:      1234 kB` style lines from /proc/<pid>/status, in bytes.
fn status_kb(status: &str, key: &str) -> Option<u64> {
    let kb: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix(key))?
        .split_ascii_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kb * 1024)
}

/// NUL-separated arguments -> (argv[0], all arguments joined by spaces).
fn parse_cmdline(raw: &[u8]) -> (String, String) {
    let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
    let argv0 = raw.split(|&b| b == 0).next().unwrap_or_default();
    (
        String::from_utf8_lossy(argv0).into_owned(),
        String::from_utf8_lossy(raw).replace('\0', " "),
    )
}

fn read_pss(dir: &Path) -> Pss {
    fs::read_to_string(dir.join("smaps_rollup"))
        .ok()
        .and_then(|s| parse_pss(&s))
        .map_or(Pss::Refused, Pss::Bytes)
}

/// `Pss:  417684 kB` from smaps_rollup, in bytes.
fn parse_pss(text: &str) -> Option<u64> {
    let kb: u64 = text
        .lines()
        .find_map(|l| l.strip_prefix("Pss:"))?
        .split_ascii_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kb * 1024)
}

/// (read_bytes, write_bytes): what actually hit the storage layer (not page-cache hits).
fn read_io(dir: &Path) -> Option<(u64, u64)> {
    let text = fs::read_to_string(dir.join("io")).ok()?;
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok())
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// comm is cut to 15 bytes; when it looks cut, take the executable name from argv[0] instead.
fn display_name(comm: &str, argv0: &str) -> Arc<str> {
    let exe = argv0.rsplit('/').next().unwrap_or(argv0);
    if comm.len() >= 15 && exe.starts_with(comm) {
        exe.into()
    } else {
        comm.into()
    }
}

/// uid -> login name from /etc/passwd. shortcut: misses LDAP/sssd users, which show as numeric uids.
fn read_users() -> HashMap<u32, Arc<str>> {
    fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?;
            let uid = f.nth(1)?.parse().ok()?;
            Some((uid, name.into()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_spaces_and_parens_in_comm() {
        let text = "1234 (Web Content (x)) S 1000 1234 1234 0 -1 4194560 5 0 0 0 \
                    250 50 0 0 20 0 31 0 98765 1000000 2048 18446744073709551615";
        let s = parse_stat(text).unwrap();
        assert_eq!(s.comm, "Web Content (x)");
        assert_eq!(
            (s.state, s.ppid, s.utime, s.stime, s.nice),
            ('S', 1000, 250, 50, 0)
        );
        assert_eq!((s.threads, s.start, s.rss_pages), (31, 98765, 2048));
        assert!(parse_stat("1234 (truncated").is_none());
    }

    #[test]
    fn cmdline_and_truncated_names() {
        let (argv0, joined) = parse_cmdline(b"/usr/bin/python3\0-m\0http.server\0");
        assert_eq!(
            (argv0.as_str(), joined.as_str()),
            ("/usr/bin/python3", "/usr/bin/python3 -m http.server")
        );
        assert_eq!(
            parse_cmdline(b""),
            (String::new(), String::new()),
            "zombies have no cmdline"
        );
        // comm is cut at 15 bytes; argv[0] restores the full name only when it matches.
        assert_eq!(
            &*display_name("steamwebhelper", "/home/alice/.steam/steamwebhelper"),
            "steamwebhelper"
        );
        assert_eq!(
            &*display_name("systemd-journal", "/usr/lib/systemd/systemd-journald"),
            "systemd-journald"
        );
        assert_eq!(
            &*display_name("Isolated Web Co", "/usr/lib/firefox/firefox"),
            "Isolated Web Co"
        );
    }

    #[test]
    fn pss_from_smaps_rollup() {
        let text = "00200000-7ffc93e56000 ---p 00000000 00:00 0  [rollup]\n\
                    Rss:              445992 kB\nPss:              417684 kB\nPss_Dirty:        307864 kB\n";
        assert_eq!(
            parse_pss(text),
            Some(417_684 * 1024),
            "Pss, not Pss_Dirty or Rss"
        );
        // Kernel threads have an empty rollup.
        assert_eq!(parse_pss(""), None);
    }
}
