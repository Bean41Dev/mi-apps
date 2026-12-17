use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Mesh, Painter, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, pos2, vec2,
};

use crate::memory::Meminfo;
use crate::settings::{self, Settings};
use crate::{cpu, disk, gpu, memory, net, sampler};

/// Shown where a value isn't available (yet, or on this hardware).
const NO_DATA: &str = "—";

#[derive(Default, Clone, Copy, PartialEq)]
enum Resource {
    #[default]
    Cpu,
    Memory,
    /// Index into `disk::Stats::disks`.
    Disk(usize),
    /// Index into `net::Stats::ifaces`; titled by interface type, see `network_title`.
    Network(usize),
    /// Index into `gpu::Stats::gpus`.
    Gpu(usize),
}

impl Resource {
    fn label(self) -> Cow<'static, str> {
        match self {
            Self::Cpu => "CPU".into(),
            Self::Memory => "Memory".into(),
            Self::Disk(i) => format!("Disk {i}").into(),
            Self::Network(_) => "Network".into(),
            Self::Gpu(i) => format!("GPU {i}").into(),
        }
    }

    fn color(self, ui: &egui::Ui) -> Color32 {
        match self {
            Self::Cpu => tone(ui, [138, 180, 248], [74, 127, 193]),
            Self::Memory => tone(ui, [195, 166, 240], [138, 102, 196]),
            Self::Disk(_) => tone(ui, [158, 217, 160], [78, 154, 87]),
            Self::Network(_) => tone(ui, [245, 185, 138], [194, 122, 69]),
            Self::Gpu(_) => tone(ui, [142, 216, 208], [58, 154, 144]),
        }
    }
}

pub struct UsageTab {
    selected: Resource,
    per_cpu: bool,
    cpu_info: cpu::Info,
    stats: Arc<Mutex<sampler::Stats>>,
    settings: Arc<Settings>,
}

impl UsageTab {
    pub fn new(stats: Arc<Mutex<sampler::Stats>>, settings: Arc<Settings>) -> Self {
        Self {
            selected: Resource::default(),
            per_cpu: false,
            cpu_info: cpu::Info::read(),
            stats,
            settings,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        // The graphs' time axis: 60 samples at the current refresh interval.
        let span = settings::history_span(self.settings.refresh());
        let span = span.as_str();
        let stats = self.stats.lock().unwrap();
        let (cpu, mem, disks, ifaces, gpus) = (
            &stats.cpu,
            &stats.memory,
            &stats.disk.disks,
            &stats.net.ifaces,
            &stats.gpu.gpus,
        );
        // Devices are listed by the sampler thread: none before its first pass, and they can be unplugged.
        if matches!(self.selected, Resource::Disk(i) if i >= disks.len())
            || matches!(self.selected, Resource::Network(i) if i >= ifaces.len())
            || matches!(self.selected, Resource::Gpu(i) if i >= gpus.len())
        {
            self.selected = Resource::Cpu;
        }
        let cpu_summary = match (cpu.total().and_then(|h| h.back()), cpu.ghz) {
            (Some(u), Some(ghz)) => format!("{:.0}%  {ghz:.2} GHz", u * 100.0),
            (Some(u), None) => format!("{:.0}%", u * 100.0),
            _ => NO_DATA.to_owned(),
        };
        let mem_summary = mem.latest.map_or_else(
            || NO_DATA.to_owned(),
            |m| {
                format!(
                    "{:.1}/{:.1} GB ({:.0}%)",
                    gib(m.in_use()),
                    gib(m.total),
                    m.in_use() as f64 / m.total as f64 * 100.0
                )
            },
        );

        egui::Panel::left("resources")
            .resizable(false)
            .exact_size(250.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                let resources = [Resource::Cpu, Resource::Memory]
                    .into_iter()
                    .chain((0..disks.len()).map(Resource::Disk))
                    .chain((0..ifaces.len()).map(Resource::Network))
                    .chain((0..gpus.len()).map(Resource::Gpu));
                for r in resources {
                    let title = match r {
                        Resource::Network(i) => network_title(ifaces, i).into(),
                        r => r.label(),
                    };
                    let (graph, summary): (_, Cow<str>) = match r {
                        Resource::Cpu => {
                            (cpu.total().map(|h| (h, 1.0)), cpu_summary.as_str().into())
                        }
                        Resource::Memory => {
                            (Some((mem.history(), 1.0)), mem_summary.as_str().into())
                        }
                        Resource::Disk(i) => {
                            let d = &disks[i];
                            let rate = d.total().back().map_or(String::new(), |b| {
                                format!("  {}/s", format_bytes(*b as u64))
                            });
                            (
                                Some((d.total(), rate_scale(peak(d.total())).0)),
                                format!("{}{rate}", d.info.kind).into(),
                            )
                        }
                        Resource::Network(i) => {
                            let iface = &ifaces[i];
                            let latest = |h: &VecDeque<f32>| {
                                h.back()
                                    .map_or_else(|| NO_DATA.to_owned(), |b| format_bits(*b))
                            };
                            let summary =
                                format!("S: {} R: {}", latest(iface.tx()), latest(iface.rx()));
                            (
                                Some((iface.total(), bit_rate_scale(peak(iface.total())).0)),
                                summary.into(),
                            )
                        }
                        Resource::Gpu(i) => {
                            let g = &gpus[i];
                            let summary = [
                                g.latest.utilization.map(|u| format!("{:.0}%", u * 100.0)),
                                g.latest.temperature_c.map(|t| format!("{t} °C")),
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join("  ");
                            let summary = if summary.is_empty() {
                                NO_DATA.to_owned()
                            } else {
                                summary
                            };
                            (Some((g.utilization(), 1.0)), summary.into())
                        }
                    };
                    if resource_entry(ui, r, &title, self.selected == r, graph, &summary).clicked()
                    {
                        self.selected = r;
                    }
                }
            });

        egui::CentralPanel::default().show(ui, |ui| match self.selected {
            Resource::Cpu => cpu_detail(ui, &self.cpu_info, cpu, &mut self.per_cpu, span),
            Resource::Memory => memory_detail(ui, mem, span),
            Resource::Disk(i) => disk_detail(ui, i, &disks[i], span),
            Resource::Network(i) => {
                network_detail(ui, i, &network_title(ifaces, i), &ifaces[i], span)
            }
            Resource::Gpu(i) => gpu_detail(ui, i, &gpus[i], span),
        });
    }
}

fn cpu_detail(
    ui: &mut egui::Ui,
    info: &cpu::Info,
    stats: &cpu::Stats,
    per_cpu: &mut bool,
    span: &str,
) {
    let r = Resource::Cpu;
    detail_header(ui, &r.label(), &info.model, |ui| {
        ui.selectable_value(per_cpu, false, "Overall");
        ui.selectable_value(per_cpu, true, "Logical processors");
    });

    caption_row(ui, "% Utilization", "100%");
    let rect = graph_rect(ui, 0.5, 160.0);
    if *per_cpu {
        paint_cpu_grid(ui.painter(), rect, r.color(ui), stats.per_cpu());
    } else {
        paint_graph(ui.painter(), rect, r.color(ui), stats.total(), (20, 10));
    }
    caption_row(ui, span, "0");
    ui.add_space(12.0);

    let or_none = |v: Option<String>| v.unwrap_or_else(|| NO_DATA.to_owned());
    let utilization = stats
        .total()
        .and_then(|h| h.back())
        .map(|u| format!("{:.0}%", u * 100.0));
    let ghz = |g: Option<f32>| or_none(g.map(|g| format!("{g:.2} GHz")));
    // Samples arrive after the first interval; until then counters are still zero.
    let live = |n: usize| or_none(stats.total().map(|_| n.to_string()));

    stat_columns(
        ui,
        &[
            ("Utilization", or_none(utilization), None),
            ("Speed", ghz(stats.ghz), None),
            ("Processes", live(stats.processes), None),
            ("Threads", live(stats.threads), None),
            (
                "Up time",
                or_none(stats.total().map(|_| format_uptime(stats.uptime))),
                None,
            ),
        ],
        &[
            ("Max speed", ghz(info.max_ghz)),
            ("Sockets", or_none(info.sockets.map(|n| n.to_string()))),
            ("Cores", or_none(info.cores.map(|n| n.to_string()))),
            ("Logical processors", info.logical.to_string()),
            ("L1 cache", or_none(info.cache[0].map(format_bytes))),
            ("L2 cache", or_none(info.cache[1].map(format_bytes))),
            ("L3 cache", or_none(info.cache[2].map(format_bytes))),
        ],
    );
}

fn memory_detail(ui: &mut egui::Ui, stats: &memory::Stats, span: &str) {
    let r = Resource::Memory;
    let latest = stats.latest.as_ref();
    let total = latest.map_or_else(|| NO_DATA.to_owned(), |m| format!("{:.1} GB", gib(m.total)));
    let in_use = latest.map_or_else(
        || NO_DATA.to_owned(),
        |m| format!("{:.0}%", m.in_use() as f64 / m.total as f64 * 100.0),
    );
    detail_header(ui, &r.label(), &in_use, |_| {});

    caption_row(ui, "Memory usage", &total);
    let rect = graph_rect(ui, 0.5, 160.0);
    paint_graph(
        ui.painter(),
        rect,
        r.color(ui),
        Some(stats.history()),
        (20, 10),
    );
    caption_row(ui, span, "0");
    ui.add_space(8.0);
    ui.weak("Memory composition");
    composition_bar(ui, r.color(ui), latest);
    ui.add_space(12.0);

    let v = |f: fn(&Meminfo) -> String| latest.map_or_else(|| NO_DATA.to_owned(), f);
    let (committed, committed_hint) = committed_stat(latest);
    stat_columns(
        ui,
        &[
            ("In use", v(|m| format_bytes(m.in_use())), None),
            ("Available", v(|m| format_bytes(m.available)), None),
            ("Cached", v(|m| format_bytes(m.cache())), None),
            ("Committed", committed, Some(committed_hint)),
            (
                "Swap used",
                v(|m| format!("{:.1}/{:.1} GB", gib(m.swap_used()), gib(m.swap_total))),
                None,
            ),
        ],
        &[
            ("Total", v(|m| format_bytes(m.total))),
            ("Buffers", v(|m| format_bytes(m.buffers))),
            ("Shared", v(|m| format_bytes(m.shared))),
            ("Dirty", v(|m| format_bytes(m.dirty))),
        ],
    );
}

/// The commit limit only means something when the kernel enforces it (strict overcommit),
/// so show it only then; otherwise "x/y" reads as being over your memory when you aren't.
fn committed_stat(meminfo: Option<&Meminfo>) -> (String, &'static str) {
    match meminfo {
        Some(m) if m.commit_enforced => (
            format!("{:.1}/{:.1} GB", gib(m.committed), gib(m.commit_limit)),
            "Memory programs have reserved / the most the kernel allows \
             (strict overcommit, vm.overcommit_memory = 2). Allocations beyond the limit fail.",
        ),
        m => (
            m.map_or_else(|| NO_DATA.to_owned(), |m| format_bytes(m.committed)),
            "Memory programs have reserved. RAM is only used once they write to it, \
             so this can exceed your RAM. No limit is enforced (vm.overcommit_memory ≠ 2).",
        ),
    }
}

/// In use | reclaimable | free, proportional to total; hover a segment for its size.
fn composition_bar(ui: &mut egui::Ui, color: Color32, meminfo: Option<&Meminfo>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, color.gamma_multiply(0.05));
    if let Some(m) = meminfo {
        let segments = [
            ("In use", m.in_use(), 0.5),
            ("Reclaimable", m.reclaimable(), 0.2),
            ("Free", m.free, 0.0),
        ];
        let mut x = rect.left();
        let mut hovered = None;
        for (name, bytes, alpha) in segments {
            let seg = Rect::from_x_y_ranges(
                x..=x + rect.width() * bytes as f32 / m.total as f32,
                rect.y_range(),
            );
            p.rect_filled(seg, 0.0, color.gamma_multiply(alpha));
            p.vline(seg.right(), rect.y_range(), Stroke::new(1.0, color));
            if resp.hover_pos().is_some_and(|pos| seg.contains(pos)) {
                hovered = Some(format!("{name}: {}", format_bytes(bytes)));
            }
            x = seg.right();
        }
        if let Some(text) = hovered {
            resp.on_hover_text(text);
        }
    }
    p.rect_stroke(rect, 0.0, Stroke::new(1.0, color), StrokeKind::Inside);
}

/// Soft pastels on the dark theme; deeper but still muted shades on the light one, where
/// pastels would wash out against the background.
fn tone(ui: &egui::Ui, dark: [u8; 3], light: [u8; 3]) -> Color32 {
    let [r, g, b] = if ui.visuals().dark_mode { dark } else { light };
    Color32::from_rgb(r, g, b)
}

/// Disk read / network receive.
fn read_color(ui: &egui::Ui) -> Color32 {
    tone(ui, [137, 194, 245], [63, 134, 200])
}

/// Disk write / network send.
fn write_color(ui: &egui::Ui) -> Color32 {
    tone(ui, [246, 193, 119], [201, 138, 46])
}

fn disk_detail(ui: &mut egui::Ui, i: usize, disk: &disk::Disk, span: &str) {
    let r = Resource::Disk(i);
    let info = &disk.info;
    let title = match used_fraction(info.space) {
        Some(used) => format!("Disk {i} ({:.0}%)", used * 100.0),
        None => format!("Disk {i}"),
    };
    detail_header(
        ui,
        &title,
        if info.model.is_empty() {
            info.kind
        } else {
            &info.model
        },
        |_| {},
    );
    space_bar(ui, r.color(ui), info.space);
    ui.add_space(4.0);
    let space = info.space.map_or_else(
        || "Not mounted".to_owned(),
        |(free, size)| format!("{} free of {}", format_bytes(free), format_bytes(size)),
    );
    ui.label(RichText::new(space).size(19.0));
    ui.add_space(8.0);

    let (scale, scale_label) = rate_scale(peak(disk.read().iter().chain(disk.write())));
    legend_row(
        ui,
        [("Read", read_color(ui)), ("Write", write_color(ui))],
        &scale_label,
    );
    let rect = graph_rect(ui, 0.5, 160.0);
    let p = ui.painter();
    paint_graph(p, rect, r.color(ui), None, (20, 10));
    paint_series(p, rect, read_color(ui), disk.read(), scale);
    paint_series(p, rect, write_color(ui), disk.write(), scale);
    caption_row(ui, span, "0");
    ui.add_space(12.0);

    let rate = |h: &VecDeque<f32>| {
        h.back().map_or_else(
            || NO_DATA.to_owned(),
            |b| format!("{}/s", format_bytes(*b as u64)),
        )
    };
    let mounts = if info.mounts.is_empty() {
        NO_DATA.to_owned()
    } else {
        info.mounts.join(", ")
    };
    stat_columns(
        ui,
        &[
            ("Read speed", rate(disk.read()), None),
            ("Write speed", rate(disk.write()), None),
            (
                "Response time",
                disk.response_ms
                    .map_or_else(|| NO_DATA.to_owned(), |ms| format!("{ms:.1} ms")),
                None,
            ),
        ],
        &[
            ("Device", info.name.clone()),
            ("Type", info.kind.to_owned()),
            ("Capacity", format_bytes(info.capacity)),
            ("Mounted at", mounts),
            (
                "System disk",
                if info.mounts.iter().any(|m| m == "/") {
                    "Yes"
                } else {
                    "No"
                }
                .to_owned(),
            ),
        ],
    );
}

/// Colored series names on the left, the graph's ceiling on the right.
fn legend_row(ui: &mut egui::Ui, series: [(&str, Color32); 2], scale_label: &str) {
    ui.horizontal(|ui| {
        for (name, color) in series {
            ui.label(RichText::new(name).color(color));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.weak(scale_label)
        });
    });
}

/// Share of the disk's mounted filesystems that unprivileged users can no longer write to.
fn used_fraction(space: Option<(u64, u64)>) -> Option<f32> {
    space
        .filter(|&(_, size)| size > 0)
        .map(|(free, size)| 1.0 - free as f32 / size as f32)
}

/// Used share of the disk's mounted filesystems; turns red from 90% like most file managers.
fn space_bar(ui: &mut egui::Ui, color: Color32, space: Option<(u64, u64)>) {
    let rect = ui
        .allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover())
        .0;
    let p = ui.painter();
    p.rect_filled(rect, 2.0, color.gamma_multiply(0.08));
    if let Some(fraction) = used_fraction(space) {
        let fill = if fraction >= 0.9 {
            tone(ui, [242, 139, 130], [208, 96, 90])
        } else {
            color
        };
        let used_rect = Rect::from_min_size(
            rect.min,
            vec2(rect.width() * fraction.min(1.0), rect.height()),
        );
        p.rect_filled(used_rect, 2.0, fill.gamma_multiply(0.7));
    }
    p.rect_stroke(rect, 2.0, Stroke::new(1.0, color), StrokeKind::Inside);
}

fn peak<'a>(values: impl IntoIterator<Item = &'a f32>) -> f32 {
    values.into_iter().fold(0.0, |a, &b| a.max(b))
}

/// The interface type ("Ethernet", "Wi-Fi"), plus its name when another interface has the same type.
fn network_title(ifaces: &[net::Iface], i: usize) -> String {
    let info = &ifaces[i].info;
    if ifaces
        .iter()
        .filter(|other| other.info.kind == info.kind)
        .count()
        > 1
    {
        format!("{} {}", info.kind, info.name)
    } else {
        info.kind.to_owned()
    }
}

fn network_detail(ui: &mut egui::Ui, i: usize, title: &str, iface: &net::Iface, span: &str) {
    let r = Resource::Network(i);
    let info = &iface.info;
    detail_header(ui, title, &info.name, |_| {});

    let (scale, scale_label) = bit_rate_scale(peak(iface.rx().iter().chain(iface.tx())));
    legend_row(
        ui,
        [("Receive", read_color(ui)), ("Send", write_color(ui))],
        &scale_label,
    );
    let rect = graph_rect(ui, 0.5, 160.0);
    let p = ui.painter();
    paint_graph(p, rect, r.color(ui), None, (20, 10));
    paint_series(p, rect, read_color(ui), iface.rx(), scale);
    paint_series(p, rect, write_color(ui), iface.tx(), scale);
    caption_row(ui, span, "0");
    ui.add_space(12.0);

    let rate = |h: &VecDeque<f32>| {
        h.back()
            .map_or_else(|| NO_DATA.to_owned(), |b| format_bits(*b))
    };
    let or_none = |v: Option<String>| v.unwrap_or_else(|| NO_DATA.to_owned());
    let mut secondary = vec![
        ("Interface", info.name.clone()),
        ("Type", info.kind.to_owned()),
        (
            "Status",
            if info.up { "Connected" } else { "Disconnected" }.to_owned(),
        ),
        ("IPv4 address", or_none(info.ipv4.map(|a| a.to_string()))),
        ("IPv6 address", or_none(info.ipv6.map(|a| a.to_string()))),
        ("MAC address", info.mac.clone()),
        ("Link speed", or_none(info.link_mbps.map(format_link_speed))),
    ];
    if let Some(dbm) = info.signal_dbm {
        secondary.push(("Signal", format!("{dbm} dBm")));
    }
    stat_columns(
        ui,
        &[
            ("Send", rate(iface.tx()), None),
            ("Receive", rate(iface.rx()), None),
            (
                "Sent",
                format_bytes(iface.tx_total),
                Some("Since the interface came up"),
            ),
            (
                "Received",
                format_bytes(iface.rx_total),
                Some("Since the interface came up"),
            ),
        ],
        &secondary,
    );
}

/// Graph ceiling for a disk transfer rate in bytes/s (binary units, at least 100 KB/s).
fn rate_scale(peak: f32) -> (f32, String) {
    nice_scale(peak, 100.0, 1024.0, ["KB/s", "MB/s", "GB/s"])
}

/// Graph ceiling for a network rate given in bytes/s, scaled and labelled in bits
/// (decimal units, at least 10 Kbps). Returns the ceiling in bytes/s.
fn bit_rate_scale(peak: f32) -> (f32, String) {
    let (bits, label) = nice_scale(peak * 8.0, 10.0, 1000.0, ["Kbps", "Mbps", "Gbps"]);
    (bits / 8.0, label)
}

/// Smallest 1-2-5 step at or above `peak`, in the largest of three `base`-spaced `units`
/// (starting at `base`) that keeps the value ≥ 1; never below `floor` of the first unit.
/// Keeps idle noise flat and the axis label readable.
fn nice_scale(peak: f32, floor: f32, base: f32, units: [&str; 3]) -> (f32, String) {
    let v = (peak / base).max(floor);
    let (value, unit, per_unit) = match v {
        v if v >= base * base => (v / (base * base), units[2], base * base * base),
        v if v >= base => (v / base, units[1], base * base),
        v => (v, units[0], base),
    };
    let magnitude = 10_f32.powi(value.log10().floor() as i32);
    let step = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * magnitude)
        .find(|s| *s >= value)
        .unwrap_or(value);
    (step * per_unit, format!("{step} {unit}"))
}

fn gpu_detail(ui: &mut egui::Ui, i: usize, gpu: &gpu::Gpu, span: &str) {
    let r = Resource::Gpu(i);
    let (info, now) = (&gpu.info, &gpu.latest);
    detail_header(ui, &r.label(), &info.name, |_| {});

    caption_row(ui, "% Utilization", "100%");
    let rect = graph_rect(ui, 0.4, 120.0);
    paint_graph(
        ui.painter(),
        rect,
        r.color(ui),
        Some(gpu.utilization()),
        (20, 10),
    );
    caption_row(ui, span, "0");
    // Memory and temperature side by side; whichever the driver reports, full width if alone.
    let memory = info.memory_total.map(|total| {
        (
            "Dedicated memory usage",
            format_bytes(total),
            gpu.memory(),
            1.0,
        )
    });
    let temperature = now
        .temperature_c
        .map(|_| ("Temperature", "100 °C".to_owned(), gpu.temperature(), 100.0));
    let charts: Vec<_> = [memory, temperature].into_iter().flatten().collect();
    if !charts.is_empty() {
        ui.add_space(8.0);
        let color = r.color(ui);
        // Same cell size whether one chart or two share the width.
        let grid = (20 / charts.len() as u32, 4);
        ui.columns(charts.len(), |columns| {
            for (ui, (title, top, history, scale)) in columns.iter_mut().zip(&charts) {
                caption_row(ui, title, top);
                let rect = graph_rect(ui, 0.3, 70.0);
                paint_graph(ui.painter(), rect, color, None, grid);
                paint_series(ui.painter(), rect, color, history, *scale);
            }
        });
    }
    ui.add_space(12.0);

    let or_none = |v: Option<String>| v.unwrap_or_else(|| NO_DATA.to_owned());
    let memory = now.memory_used.map(|used| match info.memory_total {
        Some(total) => format!("{:.1}/{:.1} GB", gib(used), gib(total)),
        None => format_bytes(used),
    });
    stat_columns(
        ui,
        &[
            (
                "Utilization",
                or_none(now.utilization.map(|u| format!("{:.0}%", u * 100.0))),
                None,
            ),
            ("Memory", or_none(memory), None),
            (
                "Temperature",
                or_none(now.temperature_c.map(|t| format!("{t} °C"))),
                None,
            ),
            (
                "Power",
                or_none(now.power_w.map(|w| format!("{w:.0} W"))),
                None,
            ),
            (
                "Clock",
                or_none(now.clock_mhz.map(|m| format!("{m} MHz"))),
                None,
            ),
            (
                "Fan",
                or_none(now.fan_percent.map(|f| format!("{f}%"))),
                None,
            ),
        ],
        &[
            (
                "Driver",
                if info.driver.is_empty() {
                    NO_DATA.to_owned()
                } else {
                    info.driver.clone()
                },
            ),
            ("Total memory", or_none(info.memory_total.map(format_bytes))),
            ("PCI address", info.pci.clone()),
            ("PCIe link", or_none(info.pcie.clone())),
        ],
    );
}

/// Big title, optional controls beside it, subtitle (model, total…) on the right.
fn detail_header(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    controls: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(30.0).strong());
        ui.add_space(16.0);
        controls(ui);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(subtitle).size(16.0));
        });
    });
    ui.add_space(8.0);
}

/// Large headline values (label, value, hover hint) on the left,
/// a key/value spec table on the right (below, if narrow).
fn stat_columns(
    ui: &mut egui::Ui,
    primary: &[(&str, String, Option<&str>)],
    secondary: &[(&str, String)],
) {
    ui.with_layout(
        Layout::left_to_right(Align::TOP).with_main_wrap(true),
        |ui| {
            ui.spacing_mut().item_spacing.x = 48.0;
            egui::Grid::new("primary_stats")
                .spacing([28.0, 10.0])
                .show(ui, |ui| {
                    for (i, (label, value, hint)) in primary.iter().enumerate() {
                        let cell = ui.vertical(|ui| {
                            ui.set_min_width(100.0);
                            match hint {
                                Some(_) => ui.weak(format!("{label} ⓘ")),
                                None => ui.weak(*label),
                            };
                            ui.add(
                                egui::Label::new(RichText::new(value).size(22.0))
                                    .wrap_mode(egui::TextWrapMode::Extend),
                            );
                        });
                        if let Some(hint) = hint {
                            cell.response.on_hover_text(*hint);
                        }
                        if i % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
            egui::Grid::new("secondary_stats")
                .num_columns(2)
                .spacing([24.0, 4.0])
                .show(ui, |ui| {
                    for (label, value) in secondary {
                        ui.weak(*label);
                        // Detail values (IP and MAC addresses, device names…) are worth copying.
                        ui.add(egui::Label::new(value).selectable(true));
                        ui.end_row();
                    }
                });
        },
    );
}

fn caption_row(ui: &mut egui::Ui, left: &str, right: &str) {
    ui.horizontal(|ui| {
        ui.weak(left);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.weak(right));
    });
}

/// Sidebar row: thumbnail graph + title + one-line summary.
/// `graph` is a history and the value that maps to its top edge.
fn resource_entry(
    ui: &mut egui::Ui,
    r: Resource,
    title: &str,
    selected: bool,
    graph: Option<(&VecDeque<f32>, f32)>,
    summary: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::click());
    let v = ui.visuals();
    let p = ui.painter();

    if selected {
        p.rect_filled(rect, 4.0, v.selection.bg_fill.gamma_multiply(0.35));
    } else if resp.hovered() {
        p.rect_filled(rect, 4.0, v.widgets.hovered.weak_bg_fill);
    }

    let thumb = Rect::from_min_size(rect.min + vec2(8.0, 10.0), vec2(64.0, 44.0));
    paint_graph(p, thumb, r.color(ui), None, (1, 1));
    if let Some((history, scale)) = graph {
        paint_series(p, thumb, r.color(ui), history, scale);
    }

    let x = thumb.right() + 12.0;
    p.text(
        pos2(x, rect.top() + 12.0),
        Align2::LEFT_TOP,
        title,
        FontId::proportional(17.0),
        v.strong_text_color(),
    );
    p.text(
        pos2(x, rect.top() + 36.0),
        Align2::LEFT_TOP,
        summary,
        FontId::proportional(13.0),
        v.weak_text_color(),
    );

    resp
}

/// Full-width graph area taking `fraction` of the remaining height, at least `min`.
fn graph_rect(ui: &mut egui::Ui, fraction: f32, min: f32) -> Rect {
    let height = (ui.available_height() * fraction).max(min);
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover())
        .0
}

/// One graph per logical CPU, laid out so cells come out roughly 3:2.
fn paint_cpu_grid(p: &Painter, rect: Rect, color: Color32, cpus: &[VecDeque<f32>]) {
    let n = cpus.len();
    if n == 0 {
        paint_graph(p, rect, color, None, (20, 10));
        return;
    }
    let cols = ((n as f32 * rect.aspect_ratio() / 1.5).sqrt().ceil() as usize).clamp(1, n);
    let rows = n.div_ceil(cols);
    let gap = 4.0;
    let cell = vec2(
        (rect.width() - gap * (cols - 1) as f32) / cols as f32,
        (rect.height() - gap * (rows - 1) as f32) / rows as f32,
    );
    for (i, history) in cpus.iter().enumerate() {
        let min = rect.min + vec2((i % cols) as f32, (i / cols) as f32) * (cell + vec2(gap, gap));
        paint_graph(
            p,
            Rect::from_min_size(min, cell),
            color,
            Some(history),
            (1, 1),
        );
    }
}

/// History graph of 0..=1 values: background, `grid` = (columns, rows) of grid cells, filled line, border.
fn paint_graph(
    p: &Painter,
    rect: Rect,
    color: Color32,
    history: Option<&VecDeque<f32>>,
    grid: (u32, u32),
) {
    p.rect_filled(rect, 0.0, color.gamma_multiply(0.05));
    let grid_stroke = Stroke::new(1.0, color.gamma_multiply(0.12));
    for i in 1..grid.1 {
        p.hline(
            rect.x_range(),
            rect.top() + rect.height() * i as f32 / grid.1 as f32,
            grid_stroke,
        );
    }
    for i in 1..grid.0 {
        p.vline(
            rect.left() + rect.width() * i as f32 / grid.0 as f32,
            rect.y_range(),
            grid_stroke,
        );
    }

    if let Some(h) = history {
        paint_series(p, rect, color, h, 1.0);
    }
    p.rect_stroke(rect, 0.0, Stroke::new(1.0, color), StrokeKind::Inside);
}

/// One history line, `scale` mapping to the top edge. Newest sample sits on the right edge;
/// a full history spans the width.
fn paint_series(p: &Painter, rect: Rect, color: Color32, history: &VecDeque<f32>, scale: f32) {
    if history.len() < 2 {
        return;
    }
    let dx = rect.width() / (sampler::HISTORY - 1) as f32;
    let newest = history.len() - 1;
    let points: Vec<_> = history
        .iter()
        .enumerate()
        .map(|(i, v)| {
            pos2(
                rect.right() - (newest - i) as f32 * dx,
                rect.bottom() - (v / scale).min(1.0) * rect.height(),
            )
        })
        .collect();
    let fill = color.gamma_multiply(0.25);
    let mut area = Mesh::default();
    for (i, pt) in points.iter().enumerate() {
        area.colored_vertex(*pt, fill);
        area.colored_vertex(pos2(pt.x, rect.bottom()), fill);
        if i > 0 {
            let b = 2 * i as u32;
            area.add_triangle(b - 2, b - 1, b);
            area.add_triangle(b - 1, b, b + 1);
        }
    }
    p.add(area);
    p.add(Shape::line(points, Stroke::new(1.5, color)));
}

/// d:hh:mm:ss.
fn format_uptime(d: std::time::Duration) -> String {
    let s = d.as_secs();
    format!(
        "{}:{:02}:{:02}:{:02}",
        s / 86400,
        s / 3600 % 24,
        s / 60 % 60,
        s % 60
    )
}

fn gib(b: u64) -> f64 {
    b as f64 / (1u64 << 30) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_shows_limit_only_when_enforced() {
        let mut m = Meminfo::default();
        (m.committed, m.commit_limit) = (55 << 30, 47 << 30);
        assert_eq!(committed_stat(Some(&m)).0, "55.0 GB");
        m.commit_enforced = true;
        assert_eq!(committed_stat(Some(&m)).0, "55.0/47.0 GB");
        assert_eq!(committed_stat(None).0, NO_DATA);
    }

    #[test]
    fn transfer_rate_scale_steps() {
        let label = |bytes: f32| rate_scale(bytes).1;
        assert_eq!(label(0.0), "100 KB/s", "idle floors at 100 KB/s");
        assert_eq!(label(150.0 * 1024.0), "200 KB/s");
        assert_eq!(
            label(100.0 * 1024.0),
            "100 KB/s",
            "exact step is not bumped"
        );
        assert_eq!(label(3.2 * 1024.0 * 1024.0), "5 MB/s");
        assert_eq!(label(700.0 * 1024.0 * 1024.0), "1000 MB/s");
        assert_eq!(label(1.5 * 1024.0 * 1024.0 * 1024.0), "2 GB/s");
        let (scale, _) = rate_scale(3.2 * 1024.0 * 1024.0);
        assert_eq!(scale, 5.0 * 1024.0 * 1024.0);
    }

    #[test]
    fn network_scale_and_units_are_bits() {
        let label = |bytes: f32| bit_rate_scale(bytes).1;
        assert_eq!(label(0.0), "10 Kbps", "idle floors at 10 Kbps");
        // 1 MB/s = 8 Mbps -> next step 10 Mbps
        assert_eq!(label(1_000_000.0), "10 Mbps");
        // Gigabit line rate (125 MB/s) is exactly 1 Gbps
        assert_eq!(label(125_000_000.0), "1 Gbps");
        assert_eq!(
            bit_rate_scale(125_000_000.0).0,
            125_000_000.0,
            "ceiling comes back in bytes/s"
        );
        assert_eq!(format_bits(6_000.0), "48 Kbps");
        assert_eq!(format_bits(312_500.0), "2.5 Mbps");
        assert_eq!(format_bits(0.0), "0 bps");
        assert_eq!(format_link_speed(1000), "1 Gbps");
        assert_eq!(format_link_speed(2500), "2.5 Gbps");
        assert_eq!(format_link_speed(100), "100 Mbps");
    }
}

/// Network rates in bits per second with decimal units, as network gear reports them.
/// One decimal below 10 only, so "S: 940 Mbps R: 940 Mbps" still fits the sidebar.
fn format_bits(bytes_per_sec: f32) -> String {
    let (value, unit) = match bytes_per_sec * 8.0 {
        b if b >= 1e9 => (b / 1e9, "Gbps"),
        b if b >= 1e6 => (b / 1e6, "Mbps"),
        b if b >= 1e3 => (b / 1e3, "Kbps"),
        b => return format!("{b:.0} bps"),
    };
    if value < 10.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

fn format_link_speed(mbps: u32) -> String {
    match mbps {
        m if m >= 1000 => format!("{} Gbps", m as f32 / 1000.0),
        m => format!("{m} Mbps"),
    }
}

/// Binary units with short labels (GB = GiB).
pub(crate) fn format_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GB", gib(b)),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
        b => format!("{} KB", b >> 10),
    }
}
