//! GPUs: NVIDIA through NVML (the driver's own library, loaded at runtime), everything else from
//! sysfs (amdgpu exposes busy %, VRAM and hwmon sensors; i915/xe expose little more than clocks).

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};

use crate::sampler::push_capped;

#[derive(Clone)]
pub struct Info {
    pub name: String,
    /// PCI address, e.g. `0000:08:00.0`.
    pub pci: String,
    pub driver: String,
    pub memory_total: Option<u64>,
    /// Current link, e.g. `16.0 GT/s x16`; GPUs drop to a slower link when idle.
    pub pcie: Option<String>,
}

/// One instantaneous reading; every sensor is optional because drivers expose different sets.
#[derive(Clone, Copy, Default)]
pub struct Reading {
    /// 0..=1
    pub utilization: Option<f32>,
    pub memory_used: Option<u64>,
    pub temperature_c: Option<u32>,
    pub power_w: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub fan_percent: Option<u32>,
}

pub struct Gpu {
    pub info: Info,
    utilization: VecDeque<f32>,
    /// Used fraction of dedicated memory.
    memory: VecDeque<f32>,
    /// °C.
    temperature: VecDeque<f32>,
    pub latest: Reading,
}

impl Gpu {
    pub fn utilization(&self) -> &VecDeque<f32> {
        &self.utilization
    }

    pub fn memory(&self) -> &VecDeque<f32> {
        &self.memory
    }

    pub fn temperature(&self) -> &VecDeque<f32> {
        &self.temperature
    }
}

#[derive(Default)]
pub struct Stats {
    /// Sorted by PCI address.
    pub gpus: Vec<Gpu>,
}

impl Stats {
    /// The GPU list is fixed at startup, so samples line up by position.
    pub fn push(&mut self, sample: Vec<(Info, Reading)>) {
        self.gpus.truncate(sample.len());
        for (i, (info, reading)) in sample.into_iter().enumerate() {
            if i == self.gpus.len() {
                self.gpus.push(Gpu {
                    info,
                    utilization: VecDeque::new(),
                    memory: VecDeque::new(),
                    temperature: VecDeque::new(),
                    latest: reading,
                });
            }
            let gpu = &mut self.gpus[i];
            if let Some(u) = reading.utilization {
                push_capped(&mut gpu.utilization, u);
            }
            if let Some(t) = reading.temperature_c {
                push_capped(&mut gpu.temperature, t as f32);
            }
            if let (Some(used), Some(total)) = (
                reading.memory_used,
                gpu.info.memory_total.filter(|&t| t > 0),
            ) {
                push_capped(&mut gpu.memory, used as f32 / total as f32);
            }
            gpu.latest = reading;
        }
    }
}

enum Source {
    Nvml(u32),
    /// `/sys/class/drm/cardN` and its hwmon directory, if any.
    Sysfs {
        card: PathBuf,
        hwmon: Option<PathBuf>,
    },
}

// shortcut: GPUs are detected once at startup; eGPU hotplug needs a restart.
pub struct Sampler {
    nvml: Option<Nvml>,
    gpus: Vec<(Info, Source)>,
}

impl Sampler {
    pub fn new() -> Self {
        let nvml = Nvml::init().ok();
        let mut gpus: Vec<(Info, Source)> = Vec::new();
        if let Some(nvml) = &nvml {
            let driver = nvml
                .sys_driver_version()
                .map_or_else(|_| "nvidia".to_owned(), |v| format!("nvidia {v}"));
            for i in 0..nvml.device_count().unwrap_or(0) {
                let Ok(d) = nvml.device_by_index(i) else {
                    continue;
                };
                let pci = d
                    .pci_info()
                    .map(|p| sysfs_pci_address(&p.bus_id))
                    .unwrap_or_default();
                let info = Info {
                    name: d.name().unwrap_or_else(|_| "NVIDIA GPU".to_owned()),
                    pcie: pcie_link(&Path::new("/sys/bus/pci/devices").join(&pci)),
                    pci,
                    driver: driver.clone(),
                    memory_total: d.memory_info().ok().map(|m| m.total),
                };
                gpus.push((info, Source::Nvml(i)));
            }
        }

        for card in drm_cards() {
            let device = card.join("device");
            let Some(pci) = fs::canonicalize(&device)
                .ok()
                .and_then(|p| Some(p.file_name()?.to_str()?.to_owned()))
            else {
                continue;
            };
            // Already covered by NVML.
            if gpus.iter().any(|(info, _)| info.pci == pci) {
                continue;
            }
            let hex = |f: &str| {
                fs::read_to_string(device.join(f))
                    .ok()
                    .and_then(|s| u16::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            };
            // Platform framebuffers (simpledrm) have no PCI ids; they aren't GPUs.
            let (Some(vendor), Some(device_id)) = (hex("vendor"), hex("device")) else {
                continue;
            };
            let vendor_name = match vendor {
                0x1002 => "AMD",
                0x8086 => "Intel",
                0x10de => "NVIDIA",
                _ => "Unknown",
            };
            let info = Info {
                name: pci_ids_name(vendor, device_id)
                    .unwrap_or_else(|| format!("{vendor_name} GPU")),
                driver: fs::read_link(device.join("driver"))
                    .ok()
                    .and_then(|p| Some(p.file_name()?.to_str()?.to_owned()))
                    .unwrap_or_default(),
                memory_total: read_num(&device.join("mem_info_vram_total")),
                pcie: pcie_link(&device),
                pci,
            };
            let hwmon = fs::read_dir(device.join("hwmon"))
                .ok()
                .and_then(|mut d| Some(d.next()?.ok()?.path()));
            gpus.push((info, Source::Sysfs { card, hwmon }));
        }
        gpus.sort_by(|a, b| a.0.pci.cmp(&b.0.pci));
        Self { nvml, gpus }
    }

    pub fn sample(&self) -> Vec<(Info, Reading)> {
        self.gpus
            .iter()
            .map(|(info, source)| {
                let reading = match source {
                    Source::Nvml(i) => self
                        .nvml
                        .as_ref()
                        .map(|n| nvml_reading(n, *i))
                        .unwrap_or_default(),
                    Source::Sysfs { card, hwmon } => sysfs_reading(card, hwmon.as_deref()),
                };
                (info.clone(), reading)
            })
            .collect()
    }
}

fn nvml_reading(nvml: &Nvml, index: u32) -> Reading {
    let Ok(d) = nvml.device_by_index(index) else {
        return Reading::default();
    };
    Reading {
        utilization: d.utilization_rates().ok().map(|u| u.gpu as f32 / 100.0),
        memory_used: d.memory_info().ok().map(|m| m.used),
        temperature_c: d.temperature(TemperatureSensor::Gpu).ok(),
        power_w: d.power_usage().ok().map(|mw| mw as f32 / 1000.0),
        clock_mhz: d.clock_info(Clock::Graphics).ok(),
        // Fanless and passively cooled cards return an error here.
        fan_percent: d.fan_speed(0).ok(),
    }
}

fn sysfs_reading(card: &Path, hwmon: Option<&Path>) -> Reading {
    let device = card.join("device");
    let hw = |f: &str| hwmon.and_then(|h| read_num(&h.join(f)));
    Reading {
        utilization: read_num(&device.join("gpu_busy_percent")).map(|p| p as f32 / 100.0),
        memory_used: read_num(&device.join("mem_info_vram_used")),
        // hwmon units: millidegrees, microwatts, hertz, PWM 0..=255.
        temperature_c: hw("temp1_input").map(|t| (t / 1000) as u32),
        power_w: hw("power1_average")
            .or_else(|| hw("power1_input"))
            .map(|uw| uw as f32 / 1e6),
        clock_mhz: hw("freq1_input")
            .map(|hz| (hz / 1_000_000) as u32)
            .or_else(|| read_num(&card.join("gt_cur_freq_mhz")).map(|m| m as u32)),
        fan_percent: hw("pwm1").map(|pwm| (pwm * 100 / 255) as u32),
    }
}

/// `/sys/class/drm/card0`, `card1`… (not connectors like `card1-DP-1` or render nodes).
fn drm_cards() -> Vec<PathBuf> {
    fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("card"))
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|e| e.path())
        .collect()
}

fn read_num(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn pcie_link(device: &Path) -> Option<String> {
    let read = |f: &str| {
        fs::read_to_string(device.join(f))
            .ok()
            .map(|s| s.trim().to_owned())
    };
    let speed = read("current_link_speed")?;
    let width = read("current_link_width")?;
    Some(format!("{} x{width}", speed.trim_end_matches(" PCIe")))
}

/// NVML says `00000000:08:00.0`; sysfs says `0000:08:00.0`.
fn sysfs_pci_address(bus_id: &str) -> String {
    match bus_id.split_once(':') {
        Some((domain, rest)) => {
            format!(
                "{:04x}:{}",
                u32::from_str_radix(domain, 16).unwrap_or(0),
                rest.to_ascii_lowercase()
            )
        }
        None => bus_id.to_ascii_lowercase(),
    }
}

fn pci_ids_name(vendor: u16, device: u16) -> Option<String> {
    ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"]
        .iter()
        .find_map(|p| fs::read_to_string(p).ok())
        .and_then(|ids| lookup_pci_name(&ids, vendor, device))
}

/// Finds the device line under its vendor in a pci.ids database and prefers the marketing name
/// in brackets: `AD103 [GeForce RTX 4080]` -> `GeForce RTX 4080`.
fn lookup_pci_name(ids: &str, vendor: u16, device: u16) -> Option<String> {
    let vendor_prefix = format!("{vendor:04x}  ");
    let device_prefix = format!("\t{device:04x}  ");
    let mut lines = ids
        .lines()
        .skip_while(|l| !l.starts_with(&vendor_prefix))
        .skip(1);
    let name = lines
        .by_ref()
        .take_while(|l| l.starts_with('\t') || l.starts_with('#'))
        .find_map(|l| l.strip_prefix(&device_prefix))?;
    let bracketed = name
        .split_once('[')
        .and_then(|(_, rest)| rest.rsplit_once(']'))
        .map(|(inner, _)| inner);
    Some(bracketed.unwrap_or(name).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDS: &str = "# comment\n\
                       1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
                       \t73bf  Navi 21 [Radeon RX 6800/6800 XT / 6900 XT]\n\
                       \t\t1002 0e3a  Radeon RX 6900 XT\n\
                       \t7340  Navi 14\n\
                       10de  NVIDIA Corporation\n\
                       \t2704  AD103 [GeForce RTX 4080]\n";

    #[test]
    fn pci_ids_lookup_prefers_marketing_name() {
        assert_eq!(
            lookup_pci_name(IDS, 0x10de, 0x2704).as_deref(),
            Some("GeForce RTX 4080")
        );
        assert_eq!(
            lookup_pci_name(IDS, 0x1002, 0x73bf).as_deref(),
            Some("Radeon RX 6800/6800 XT / 6900 XT")
        );
        assert_eq!(
            lookup_pci_name(IDS, 0x1002, 0x7340).as_deref(),
            Some("Navi 14")
        );
        // A device id under another vendor must not match.
        assert_eq!(lookup_pci_name(IDS, 0x1002, 0x2704), None);
        assert_eq!(lookup_pci_name(IDS, 0x8086, 0x0001), None);
    }

    #[test]
    fn nvml_bus_id_matches_sysfs() {
        assert_eq!(sysfs_pci_address("00000000:08:00.0"), "0000:08:00.0");
        assert_eq!(sysfs_pci_address("00000000:0A:00.0"), "0000:0a:00.0");
    }
}
