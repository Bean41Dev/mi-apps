//! One background thread samples every resource once per interval (a user setting).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::settings::Settings;
use crate::{cpu, disk, gpu, memory, net, procs};

/// Samples kept per graph (one per interval).
pub const HISTORY: usize = 60;

#[derive(Default)]
pub struct Stats {
    pub cpu: cpu::Stats,
    pub memory: memory::Stats,
    pub disk: disk::Stats,
    pub net: net::Stats,
    pub gpu: gpu::Stats,
    pub procs: procs::Stats,
}

/// Starts the sampler thread; it lives as long as the process, so graphs keep
/// filling while the window is hidden. `processes_visible` is set by the UI while the
/// Processes tab is open, which is the only place per-process memory (PSS) is shown.
/// A new refresh interval takes effect after the current wait.
pub fn spawn(
    ctx: egui::Context,
    processes_visible: Arc<AtomicBool>,
    settings: Arc<Settings>,
) -> Arc<Mutex<Stats>> {
    let stats = Arc::new(Mutex::new(Stats::default()));
    let shared = Arc::clone(&stats);
    std::thread::Builder::new()
        .name("sampler".into())
        .spawn(move || {
            let (mut cpu, mut disk, mut net) = (
                cpu::Sampler::new(),
                disk::Sampler::new(),
                net::Sampler::new(),
            );
            let gpu = gpu::Sampler::new();
            let mut procs = procs::Sampler::new();
            // Show the per-device tabs and the instantaneous numbers right away; rates follow next tick.
            let (gpu_sample, meminfo) = (gpu.sample(), memory::read());
            let proc_list = procs.sample(processes_visible.load(Ordering::Relaxed));
            let (disk_sample, net_sample) = (disk.sample(), net.sample());
            let mut s = shared.lock().unwrap();
            s.gpu.push(gpu_sample);
            s.memory.push(meminfo);
            s.disk.push(disk_sample);
            s.net.push(net_sample);
            s.procs.push(proc_list);
            drop(s);
            ctx.request_repaint();
            loop {
                std::thread::sleep(settings.refresh());
                // Read outside the lock so the UI never waits on file IO.
                let (cpu_sample, meminfo) = (cpu.sample(), memory::read());
                let (disk_sample, net_sample, gpu_sample) =
                    (disk.sample(), net.sample(), gpu.sample());
                let proc_list = procs.sample(processes_visible.load(Ordering::Relaxed));
                let mut s = shared.lock().unwrap();
                s.cpu.push(cpu_sample);
                s.memory.push(meminfo);
                s.disk.push(disk_sample);
                s.net.push(net_sample);
                s.gpu.push(gpu_sample);
                s.procs.push(proc_list);
                drop(s);
                ctx.request_repaint();
            }
        })
        .expect("spawn sampler thread");
    stats
}

/// Appends to a rolling window of [`HISTORY`] samples.
pub fn push_capped(history: &mut VecDeque<f32>, value: f32) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}
