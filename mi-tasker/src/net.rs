//! Network interfaces: traffic from /proc/net/dev, facts from /sys/class/net, addresses from getifaddrs.

use std::collections::{HashMap, VecDeque};
use std::ffi::CStr;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::Instant;

use crate::sampler::push_capped;

pub struct Info {
    pub name: String,
    pub kind: &'static str,
    pub up: bool,
    pub mac: String,
    pub ipv4: Option<Ipv4Addr>,
    /// First non-link-local address.
    pub ipv6: Option<Ipv6Addr>,
    pub link_mbps: Option<u32>,
    /// Wi-Fi only.
    pub signal_dbm: Option<i32>,
}

pub struct Iface {
    pub info: Info,
    /// Bytes per second.
    rx: VecDeque<f32>,
    tx: VecDeque<f32>,
    total: VecDeque<f32>,
    /// Bytes since the interface came up.
    pub rx_total: u64,
    pub tx_total: u64,
}

impl Iface {
    pub fn rx(&self) -> &VecDeque<f32> {
        &self.rx
    }

    pub fn tx(&self) -> &VecDeque<f32> {
        &self.tx
    }

    /// rx + tx.
    pub fn total(&self) -> &VecDeque<f32> {
        &self.total
    }
}

#[derive(Default)]
pub struct Stats {
    /// Sorted by name; follows hotplug.
    pub ifaces: Vec<Iface>,
}

impl Stats {
    pub fn push(&mut self, sample: Sample) {
        let mut old: HashMap<_, _> = self
            .ifaces
            .drain(..)
            .map(|i| (i.info.name.clone(), i))
            .collect();
        for s in sample.ifaces {
            let mut iface = match old.remove(&s.info.name) {
                Some(i) => Iface { info: s.info, ..i },
                None => Iface {
                    info: s.info,
                    rx: VecDeque::new(),
                    tx: VecDeque::new(),
                    total: VecDeque::new(),
                    rx_total: 0,
                    tx_total: 0,
                },
            };
            (iface.rx_total, iface.tx_total) = s.counters;
            if let Some((rx, tx)) = s.rates {
                push_capped(&mut iface.rx, rx);
                push_capped(&mut iface.tx, tx);
                push_capped(&mut iface.total, rx + tx);
            }
            self.ifaces.push(iface);
        }
    }
}

pub struct Sample {
    ifaces: Vec<IfaceSample>,
}

struct IfaceSample {
    info: Info,
    counters: (u64, u64),
    /// None the first time an interface is seen: rates need two readings.
    rates: Option<(f32, f32)>,
}

pub struct Sampler {
    prev: HashMap<String, (u64, u64)>,
    at: Instant,
}

impl Sampler {
    /// The first `sample` lists the interfaces without rates and sets the baseline for the next one.
    pub fn new() -> Self {
        Self {
            prev: HashMap::new(),
            at: Instant::now(),
        }
    }

    pub fn sample(&mut self) -> Sample {
        let secs = std::mem::replace(&mut self.at, Instant::now())
            .elapsed()
            .as_secs_f32();
        let counters = read_counters();
        let default = default_route_iface();
        let mut addrs = addresses();
        let wifi_signal = read_wifi_signal();

        let mut names: Vec<&String> = counters
            .keys()
            // shortcut: virtual interfaces (VPN, bridges) only show when they carry the default route.
            .filter(|n| {
                Path::new("/sys/class/net").join(n).join("device").exists()
                    || default.as_ref() == Some(n)
            })
            .collect();
        names.sort();

        let ifaces = names
            .into_iter()
            .map(|name| {
                let c = counters[name];
                let rates = self.prev.get(name).map(|&(rx0, tx0)| {
                    (
                        c.0.saturating_sub(rx0) as f32 / secs,
                        c.1.saturating_sub(tx0) as f32 / secs,
                    )
                });
                let (ipv4, ipv6) = addrs.remove(name).unwrap_or_default();
                let info = Info::read(name, ipv4, ipv6, wifi_signal.get(name).copied());
                IfaceSample {
                    info,
                    counters: c,
                    rates,
                }
            })
            .collect();
        self.prev = counters;
        Sample { ifaces }
    }
}

impl Info {
    fn read(
        name: &str,
        ipv4: Option<Ipv4Addr>,
        ipv6: Option<Ipv6Addr>,
        signal_dbm: Option<i32>,
    ) -> Self {
        let sys = Path::new("/sys/class/net").join(name);
        let read = |f: &str| {
            fs::read_to_string(sys.join(f))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        };
        let kind = if sys.join("wireless").exists() {
            "Wi-Fi"
        } else if sys.join("device").exists() {
            "Ethernet"
        } else {
            "Virtual"
        };
        Self {
            name: name.to_owned(),
            kind,
            up: read("operstate") == "up",
            mac: read("address"),
            ipv4,
            ipv6,
            // Wi-Fi and disconnected links report -1 or fail to read.
            link_mbps: read("speed").parse().ok().filter(|&s: &u32| s > 0),
            signal_dbm,
        }
    }
}

/// Interface -> (rx bytes, tx bytes) from /proc/net/dev.
fn parse_net_dev(text: &str) -> HashMap<String, (u64, u64)> {
    text.lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let f: Vec<u64> = rest
                .split_ascii_whitespace()
                .map(|v| v.parse().unwrap_or(0))
                .collect();
            // Receive: bytes packets errs drop fifo frame compressed multicast | Transmit: bytes …
            Some((name.trim().to_owned(), (*f.first()?, *f.get(8)?)))
        })
        .collect()
}

fn read_counters() -> HashMap<String, (u64, u64)> {
    parse_net_dev(&fs::read_to_string("/proc/net/dev").unwrap_or_default())
}

/// The interface of the IPv4 default route (destination 0.0.0.0) with the lowest metric.
fn parse_default_route(text: &str) -> Option<String> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_ascii_whitespace().collect();
            let metric: u32 = f.get(6)?.parse().ok()?;
            (f.get(1) == Some(&"00000000")).then(|| (metric, f[0]))
        })
        .min()
        .map(|(_, name)| name.to_owned())
}

fn default_route_iface() -> Option<String> {
    parse_default_route(&fs::read_to_string("/proc/net/route").ok()?)
}

/// Interface -> signal level in dBm, from /proc/net/wireless (`wlan0: 0000 58. -52. -256 …`).
fn read_wifi_signal() -> HashMap<String, i32> {
    let text = fs::read_to_string("/proc/net/wireless").unwrap_or_default();
    text.lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let level = rest.split_ascii_whitespace().nth(2)?.trim_end_matches('.');
            Some((name.trim().to_owned(), level.parse().ok()?))
        })
        .collect()
}

/// Interface -> (first IPv4, first non-link-local IPv6).
fn addresses() -> HashMap<String, (Option<Ipv4Addr>, Option<Ipv6Addr>)> {
    let mut out: HashMap<String, (Option<Ipv4Addr>, Option<Ipv6Addr>)> = HashMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: on success getifaddrs hands us a linked list that stays valid until freeifaddrs;
    // every pointer read below comes from that list and is null-checked or documented non-null.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while let Some(ifa) = cur.as_ref() {
            cur = ifa.ifa_next;
            let Some(addr) = ifa.ifa_addr.as_ref() else {
                continue;
            };
            let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            let entry = out.entry(name).or_default();
            match i32::from(addr.sa_family) {
                libc::AF_INET => {
                    let sin = &*ifa.ifa_addr.cast::<libc::sockaddr_in>();
                    entry
                        .0
                        .get_or_insert(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
                }
                libc::AF_INET6 => {
                    let ip = Ipv6Addr::from(
                        (*ifa.ifa_addr.cast::<libc::sockaddr_in6>())
                            .sin6_addr
                            .s6_addr,
                    );
                    if !ip.is_unicast_link_local() {
                        entry.1.get_or_insert(ip);
                    }
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_net_dev_counters() {
        let text = "Inter-|   Receive  |  Transmit\n face |bytes packets|bytes packets\n\
                    \x20   lo: 1132920 9649 0 0 0 0 0 0 1132920 9649 0 0 0 0 0 0\n\
                    enp4s0: 5126556116 3759247 0 10422 0 0 0 79757 86139200 597514 0 2 0 0 0 0\n";
        let c = parse_net_dev(text);
        assert_eq!(c["enp4s0"], (5_126_556_116, 86_139_200));
        assert_eq!(c["lo"], (1_132_920, 1_132_920));
    }

    #[test]
    fn default_route_picks_lowest_metric() {
        let text = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
                    wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\n\
                    docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\n\
                    enp4s0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n";
        assert_eq!(parse_default_route(text).as_deref(), Some("enp4s0"));
        assert_eq!(parse_default_route("Iface\tDestination\n"), None);
    }
}
