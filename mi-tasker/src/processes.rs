use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Layout, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use rustix::process::{Pid, Signal, kill_process};

use crate::procs::{self, Process};
use crate::settings::Settings;
use crate::usage::format_bytes;
use crate::{launch, sampler, table};

#[derive(Clone, Copy, PartialEq)]
enum SortBy {
    Name,
    Pid,
    User,
    Cpu,
    Memory,
    Disk,
}

impl SortBy {
    /// Numbers read best biggest-first and right-aligned.
    fn numeric(self) -> bool {
        matches!(self, Self::Cpu | Self::Memory | Self::Disk)
    }
}

const COLUMNS: [(&str, SortBy); 6] = [
    ("Name", SortBy::Name),
    ("PID", SortBy::Pid),
    ("User", SortBy::User),
    ("CPU", SortBy::Cpu),
    ("Memory", SortBy::Memory),
    ("Disk", SortBy::Disk),
];

/// An app: every process sharing a name, with `total` summing their usage.
struct Group<'a> {
    total: Process,
    members: Vec<&'a Process>,
}

/// One table line; an expanded group is followed by its members.
enum Row<'a> {
    Group(&'a Group<'a>, bool),
    Process(&'a Process, bool),
}

#[derive(Clone, PartialEq)]
enum Selection {
    App(Arc<str>),
    Process(u32),
}

pub struct ProcessesTab {
    stats: Arc<Mutex<sampler::Stats>>,
    settings: Arc<Settings>,
    filter: String,
    sort: SortBy,
    descending: bool,
    selected: Option<Selection>,
    /// Names of expanded apps; kept across refreshes and sorting.
    expanded: HashSet<Arc<str>>,
    /// Why the last End task failed; cleared by the next attempt.
    error: Option<String>,
    /// Details pane contents: (pid, read at, details or None if it exited). Re-read once a second,
    /// not every frame, because frames also come from mouse movement.
    details: Option<(u32, Instant, Option<procs::Details>)>,
}

impl ProcessesTab {
    pub fn new(stats: Arc<Mutex<sampler::Stats>>, settings: Arc<Settings>) -> Self {
        Self {
            stats,
            settings,
            filter: String::new(),
            sort: SortBy::Cpu,
            descending: true,
            selected: None,
            expanded: HashSet::new(),
            error: None,
            details: None,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let stats = Arc::clone(&self.stats);
        let stats = stats.lock().unwrap();
        let needle = self.filter.to_lowercase();
        let matching: Vec<&Process> = stats
            .procs
            .list
            .iter()
            .filter(|p| matches(p, &needle))
            .collect();
        let mut groups = group_by_app(&matching);
        sort(&mut groups, |g| &g.total, self.sort, self.descending);
        for g in &mut groups {
            sort(&mut g.members, |p| p, self.sort, self.descending);
        }
        let mut rows = Vec::with_capacity(matching.len());
        for g in &groups {
            match g.members.as_slice() {
                [only] => rows.push(Row::Process(only, false)),
                members => {
                    let expanded = self.expanded.contains(&g.total.name);
                    rows.push(Row::Group(g, expanded));
                    if expanded {
                        rows.extend(members.iter().map(|p| Row::Process(p, true)));
                    }
                }
            }
        }
        // Only act on what's on screen: a selection hidden by the filter, collapsed, or exited doesn't count.
        let targets: Option<Vec<&Process>> = self.selected.as_ref().and_then(|s| {
            rows.iter().find_map(|r| match (r, s) {
                (Row::Group(g, _), Selection::App(name)) if g.total.name == *name => {
                    Some(g.members.clone())
                }
                (Row::Process(p, _), Selection::Process(pid)) if p.pid == *pid => Some(vec![*p]),
                _ => None,
            })
        });

        // The details pane is for one process, not an app group.
        let detail_process = match (&self.selected, &targets) {
            (Some(Selection::Process(_)), Some(t)) => t.first().copied(),
            _ => None,
        };
        if let Some(p) = detail_process {
            let stale = self
                .details
                .as_ref()
                .is_none_or(|(pid, at, _)| *pid != p.pid || at.elapsed() >= Duration::from_secs(1));
            if stale {
                self.details = Some((p.pid, Instant::now(), procs::details(p.pid)));
            }
            let details = self.details.as_ref().and_then(|(_, _, d)| d.as_ref());
            egui::Panel::bottom("process_details")
                .resizable(true)
                .default_size(250.0)
                .show(ui, |ui| details_pane(ui, p, details));
        }

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Search processes").desired_width(260.0));
                ui.weak(format!("{} processes in {} apps", matching.len(), groups.len()));
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(targets.is_some(), egui::Button::new("End task")).clicked()
                        && let Some(targets) = &targets
                    {
                        self.error = end_all(targets, Signal::TERM);
                    }
                });
            });
            ui.add_space(6.0);

            let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
            // Full command lines are long; the table scrolls sideways rather than cutting them.
            egui::ScrollArea::horizontal().show(ui, |ui| {
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(Sense::click())
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::initial(220.0).at_least(120.0).clip(true))
                    .column(Column::initial(70.0).at_least(50.0))
                    .column(Column::initial(100.0).at_least(60.0).clip(true))
                    .columns(Column::initial(90.0).at_least(60.0), 3)
                    .column(Column::auto().at_least(200.0))
                    .header(24.0, |mut header| {
                        let pss_every = procs::PSS_EVERY as f32 * self.settings.refresh().as_secs_f32();
                        for (label, by) in COLUMNS {
                            header.col(|ui| {
                                let sorted = (self.sort == by).then_some(self.descending);
                                let response = table::sort_header(ui, label, sorted, by.numeric());
                                let clicked = match by {
                                    SortBy::Memory => response.on_hover_text(format!(
                                        "Proportional set size: memory shared between processes is split among them, \
                                         so app totals add up. Refreshed every {pss_every} s.\n\
                                         Other users' processes show resident memory (shared memory counted in full)."
                                    )),
                                    _ => response,
                                }
                                .clicked();
                                if clicked {
                                    table::toggle_sort(&mut self.sort, &mut self.descending, by, by.numeric());
                                }
                            });
                        }
                        header.col(|ui| {
                            ui.strong("Command line");
                        });
                    })
                    .body(|body| {
                        // Arrow slot so single-process apps line up with group names; members sit one step deeper.
                        const INDENT: f32 = 20.0;
                        body.rows(row_height, rows.len(), |mut row| {
                            let line = &rows[row.index()];
                            let (p, this, members): (&Process, Selection, Vec<&Process>) = match line {
                                Row::Group(g, _) => (&g.total, Selection::App(g.total.name.clone()), g.members.clone()),
                                Row::Process(p, _) => (p, Selection::Process(p.pid), vec![*p]),
                            };
                            row.set_selected(self.selected.as_ref() == Some(&this) && targets.is_some());
                            row.col(|ui| match line {
                                Row::Group(g, expanded) => {
                                    let arrow = egui::Button::new(if *expanded { "⏷" } else { "⏵" }).frame(false).small();
                                    if ui.add_sized([INDENT - ui.spacing().item_spacing.x, ui.available_height()], arrow).clicked() {
                                        toggle(&mut self.expanded, &g.total.name);
                                    }
                                    ui.label(format!("{} ({})", g.total.name, g.members.len()));
                                }
                                Row::Process(p, member) => {
                                    ui.add_space(if *member { 2.0 * INDENT } else { INDENT });
                                    ui.label(&*p.name);
                                }
                            });
                            row.col(|ui| {
                                if let Row::Process(p, _) = line {
                                    right(ui, p.pid.to_string());
                                }
                            });
                            row.col(|ui| {
                                ui.label(&*p.user);
                            });
                            row.col(|ui| right(ui, if p.cpu == 0.0 { "0%".into() } else { format!("{:.1}%", p.cpu * 100.0) }));
                            row.col(|ui| right(ui, format_bytes(p.memory)));
                            row.col(|ui| right(ui, p.disk.map_or_else(|| "—".into(), |d| format!("{}/s", format_bytes(d as u64)))));
                            row.col(|ui| {
                                if let Row::Process(p, _) = line {
                                    ui.add(egui::Label::new(&*p.cmdline).wrap_mode(egui::TextWrapMode::Extend));
                                }
                            });

                            let response = row.response();
                            if response.clicked() || response.secondary_clicked() {
                                self.selected = Some(this.clone());
                            }
                            if let (true, Selection::App(name)) = (response.double_clicked(), &this) {
                                toggle(&mut self.expanded, name);
                            }
                            response.context_menu(|ui| {
                                // For an app, its first (lowest pid) process: `p` is the group total.
                                let exe = procs::exe_path(p.pid);
                                let hidden = "Linux only reveals other users' programs to root";
                                let open = |ui: &mut egui::Ui, label: &str| {
                                    ui.add_enabled(exe.is_some(), egui::Button::new(label))
                                        .on_disabled_hover_text(hidden)
                                        .clicked()
                                };
                                if open(ui, "Open in file explorer")
                                    && let Some(exe) = &exe
                                {
                                    launch::show_in_file_manager(exe.clone());
                                }
                                if open(ui, "Open in terminal")
                                    && let Some(dir) = exe.as_deref().and_then(std::path::Path::parent)
                                {
                                    self.error = launch::open_terminal(dir).err();
                                }
                                ui.separator();
                                if ui.button("End task").clicked() {
                                    self.error = end_all(&members, Signal::TERM);
                                }
                                if ui.button("Force kill").on_hover_text("SIGKILL: the process can't clean up or save").clicked() {
                                    self.error = end_all(&members, Signal::KILL);
                                }
                            });
                        });
                    });
            });
        });
    }
}

fn details_pane(ui: &mut egui::Ui, p: &Process, details: Option<&procs::Details>) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(&*p.name).size(18.0).strong());
        ui.weak(format!("PID {}", p.pid));
    });
    let Some(d) = details else {
        ui.weak("The process has exited.");
        return;
    };
    let not_permitted = || "— (not permitted)".to_owned();
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            egui::Grid::new("process_details")
                .num_columns(4)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    let pair = |ui: &mut egui::Ui, label: &str, value: String| {
                        ui.weak(label);
                        ui.label(value);
                    };
                    pair(
                        ui,
                        "Parent",
                        format!("{} ({})", d.parent.as_deref().unwrap_or("?"), d.ppid),
                    );
                    pair(ui, "State", d.state.to_owned());
                    ui.end_row();
                    pair(ui, "User", p.user.to_string());
                    pair(ui, "Threads", d.threads.to_string());
                    ui.end_row();
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |t| t.as_secs());
                    let started = d.started.map_or_else(
                        || "—".to_owned(),
                        |t| {
                            format!(
                                "{} ({} ago)",
                                local_time(t),
                                format_age(now.saturating_sub(t))
                            )
                        },
                    );
                    pair(ui, "Started", started);
                    pair(ui, "CPU time", format_duration(d.cpu_time));
                    ui.end_row();
                    let memory = [
                        d.pss.map(|b| format!("PSS {}", format_bytes(b))),
                        Some(format!("RSS {}", format_bytes(d.rss))),
                    ]
                    .into_iter()
                    .chain([d.swap.map(|b| format!("Swap {}", format_bytes(b)))])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                    pair(ui, "Memory", memory);
                    let io = d.io.map_or_else(not_permitted, |(r, w)| {
                        format!("{} read · {} written", format_bytes(r), format_bytes(w))
                    });
                    pair(ui, "Disk I/O", io);
                    ui.end_row();
                    pair(ui, "Nice", d.nice.to_string());
                    ui.end_row();
                });
            ui.add_space(6.0);
            egui::Grid::new("process_paths")
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.weak("Executable");
                    ui.add(
                        egui::Label::new(d.exe.clone().unwrap_or_else(not_permitted))
                            .selectable(true),
                    );
                    ui.end_row();
                    ui.weak("Working directory");
                    ui.add(
                        egui::Label::new(d.cwd.clone().unwrap_or_else(not_permitted))
                            .selectable(true),
                    );
                    ui.end_row();
                    ui.weak("Command line");
                    ui.add(egui::Label::new(&d.cmdline).wrap().selectable(true));
                    ui.end_row();
                });
        });
}

/// Local wall-clock time: `14:32:05` for today, else `2026-12-14 09:12`.
pub(crate) fn local_time(unix: u64) -> String {
    let local = |t: u64| {
        let t = t as libc::time_t;
        // SAFETY: localtime_r only reads `t` and writes the `tm` we own; a zeroed tm is a valid
        // starting value. It returns null on failure, which we check.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            (!libc::localtime_r(&t, &mut tm).is_null()).then_some(tm)
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match (local(unix), local(now)) {
        (Some(t), Some(n)) if (t.tm_year, t.tm_yday) == (n.tm_year, n.tm_yday) => {
            format!("{:02}:{:02}:{:02}", t.tm_hour, t.tm_min, t.tm_sec)
        }
        (Some(t), _) => format!(
            "{}-{:02}-{:02} {:02}:{:02}",
            t.tm_year + 1900,
            t.tm_mon + 1,
            t.tm_mday,
            t.tm_hour,
            t.tm_min
        ),
        _ => "—".to_owned(),
    }
}

/// Coarse age: `42s`, `13m`, `2h 13m`, `3d 4h`.
fn format_age(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h {}m", s / 3600, s / 60 % 60),
        s => format!("{}d {}h", s / 86400, s / 3600 % 24),
    }
}

/// `h:mm:ss`, hours unbounded.
fn format_duration(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn right(ui: &mut egui::Ui, text: String) {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(text));
}

fn toggle(expanded: &mut HashSet<Arc<str>>, name: &Arc<str>) {
    if !expanded.remove(name) {
        expanded.insert(name.clone());
    }
}

/// Groups processes by name. The group's `total` sums CPU, memory and disk (disk only over the
/// members whose I/O is readable), takes the lowest pid for stable ordering, and names one user
/// only when all members share it.
fn group_by_app<'a>(procs: &[&'a Process]) -> Vec<Group<'a>> {
    let mut by_name: HashMap<&str, Vec<&'a Process>> = HashMap::new();
    for p in procs {
        by_name.entry(&p.name).or_default().push(p);
    }
    by_name
        .into_values()
        .map(|members| {
            let first = members[0];
            let total = Process {
                pid: members.iter().map(|p| p.pid).min().unwrap_or(first.pid),
                name: first.name.clone(),
                user: if members.iter().all(|p| p.user == first.user) {
                    first.user.clone()
                } else {
                    "multiple".into()
                },
                cpu: members.iter().map(|p| p.cpu).sum(),
                memory: members.iter().map(|p| p.memory).sum(),
                disk: members.iter().filter_map(|p| p.disk).reduce(|a, b| a + b),
                cmdline: "".into(),
            };
            Group { total, members }
        })
        .collect()
}

/// Case-insensitive match on name, user, pid or command line; `needle` is already lowercase.
fn matches(p: &Process, needle: &str) -> bool {
    needle.is_empty()
        || p.name.to_lowercase().contains(needle)
        || p.user.to_lowercase().contains(needle)
        || p.pid.to_string().contains(needle)
        || p.cmdline.to_lowercase().contains(needle)
}

/// Sorts anything that has (or sums up to) a process row. Ties fall back to pid so equal rows
/// (e.g. many at 0% CPU) keep their place between refreshes.
fn sort<T>(rows: &mut [T], process: impl Fn(&T) -> &Process, by: SortBy, descending: bool) {
    rows.sort_by(|a, b| {
        let (a, b) = (process(a), process(b));
        let lower = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
        let order = match by {
            SortBy::Name => lower(&a.name).cmp(&lower(&b.name)),
            SortBy::Pid => Ordering::Equal,
            SortBy::User => a.user.cmp(&b.user),
            SortBy::Cpu => a.cpu.total_cmp(&b.cpu),
            SortBy::Memory => a.memory.cmp(&b.memory),
            // Unreadable (other users') sorts below 0 B/s.
            SortBy::Disk => a.disk.unwrap_or(-1.0).total_cmp(&b.disk.unwrap_or(-1.0)),
        }
        .then(a.pid.cmp(&b.pid));
        if descending { order.reverse() } else { order }
    });
}

/// Signals every process (one, or a whole app); reports the first failure.
fn end_all(targets: &[&Process], signal: Signal) -> Option<String> {
    targets.iter().filter_map(|p| send_signal(p, signal)).next()
}

/// Sends `signal`; returns a message for the user when it didn't go through.
fn send_signal(p: &Process, signal: Signal) -> Option<String> {
    let target = Pid::from_raw(p.pid as i32)?;
    match kill_process(target, signal) {
        // Already gone counts as done.
        Ok(()) | Err(rustix::io::Errno::SRCH) => None,
        Err(rustix::io::Errno::PERM) => Some(format!(
            "Not allowed to end {} ({}): it belongs to {}",
            p.name, p.pid, p.user
        )),
        Err(e) => Some(format!("Couldn't end {} ({}): {e}", p.name, p.pid)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, name: &str, cpu: f32, disk: Option<f32>) -> Process {
        Process {
            pid,
            name: name.into(),
            user: "alice".into(),
            cpu,
            memory: 0,
            disk,
            cmdline: "".into(),
        }
    }

    #[test]
    fn sorting_is_case_insensitive_and_stable_on_ties() {
        let list = [
            proc(30, "zed", 0.0, None),
            proc(10, "Alpha", 0.0, Some(5.0)),
            proc(20, "beta", 0.5, Some(0.0)),
        ];
        let mut rows: Vec<&Process> = list.iter().collect();
        let pids = |rows: &[&Process]| rows.iter().map(|p| p.pid).collect::<Vec<_>>();

        sort(&mut rows, |p| p, SortBy::Name, false);
        assert_eq!(pids(&rows), [10, 20, 30]);
        sort(&mut rows, |p| p, SortBy::Cpu, true);
        assert_eq!(
            pids(&rows),
            [20, 30, 10],
            "ties at 0% fall back to pid, reversed with the sort"
        );
        sort(&mut rows, |p| p, SortBy::Disk, true);
        assert_eq!(pids(&rows), [10, 20, 30], "unreadable disk sorts last");
    }

    #[test]
    fn apps_group_by_name_and_sum_usage() {
        let mut root = proc(5, "brave", 0.25, None);
        root.user = "root".into();
        let list = [
            proc(9, "brave", 0.5, Some(100.0)),
            proc(7, "fish", 0.0, Some(0.0)),
            root,
            proc(8, "brave", 0.0, Some(50.0)),
        ];
        let refs: Vec<&Process> = list.iter().collect();
        let mut groups = group_by_app(&refs);
        sort(&mut groups, |g| &g.total, SortBy::Cpu, true);

        let brave = &groups[0].total;
        assert_eq!((&*brave.name, groups[0].members.len()), ("brave", 3));
        assert_eq!(
            (brave.pid, brave.cpu, brave.disk),
            (5, 0.75, Some(150.0)),
            "lowest pid; unreadable disk skipped"
        );
        assert_eq!(&*brave.user, "multiple");
        assert_eq!(
            (&*groups[1].total.name, &*groups[1].total.user),
            ("fish", "alice")
        );
    }

    #[test]
    fn end_task_terminates_the_process() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let p = proc(child.id(), "sleep", 0.0, None);
        assert_eq!(send_signal(&p, Signal::TERM), None);
        assert_eq!(
            child.wait().unwrap().signal(),
            Some(rustix::process::Signal::TERM.as_raw())
        );
        // Ending a process that's already gone is not an error.
        assert_eq!(send_signal(&p, Signal::TERM), None);
    }

    #[test]
    fn filter_matches_name_user_pid_and_cmdline() {
        let mut p = proc(4242, "Firefox", 0.0, None);
        p.cmdline = "/usr/lib/firefox/firefox --profile Work".into();
        assert!(matches(&p, ""));
        assert!(matches(&p, "fire"));
        assert!(matches(&p, "alice"));
        assert!(matches(&p, "424"));
        assert!(matches(&p, "profile work"));
        assert!(!matches(&p, "chrome"));
    }

    #[test]
    fn age_and_duration_formats() {
        assert_eq!(format_age(42), "42s");
        assert_eq!(format_age(13 * 60 + 5), "13m");
        assert_eq!(format_age(2 * 3600 + 13 * 60), "2h 13m");
        assert_eq!(format_age(3 * 86400 + 4 * 3600 + 59), "3d 4h");
        assert_eq!(
            format_duration(Duration::from_secs(27 * 3600 + 5 * 60 + 9)),
            "27:05:09"
        );
    }
}
