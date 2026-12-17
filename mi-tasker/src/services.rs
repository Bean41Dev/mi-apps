//! Services tab: every systemd service (system and user) with start, stop and restart.

use std::cmp::Ordering;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Layout, Sense};
use egui_extras::{Column, TableBuilder};

use crate::systemd::{self, Service, Verb};
use crate::table;

#[derive(Clone, Copy, PartialEq)]
enum Show {
    All,
    Running,
    Failed,
    Stopped,
}

impl Show {
    fn includes(self, s: &Service) -> bool {
        let failed = s.active == "failed";
        match self {
            Self::All => true,
            Self::Running => s.running(),
            Self::Failed => failed,
            Self::Stopped => !s.running() && !failed,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SortBy {
    Name,
    Description,
    Type,
    State,
    Startup,
    Pid,
}

const COLUMNS: [(&str, SortBy); 6] = [
    ("Name", SortBy::Name),
    ("Description", SortBy::Description),
    ("Type", SortBy::Type),
    ("State", SortBy::State),
    ("Startup", SortBy::Startup),
    ("PID", SortBy::Pid),
];

/// Filled in by background threads: listing makes systemd scan unit files (~0.5 s), and an
/// action may wait on a password prompt and then on the service itself.
#[derive(Default)]
struct Shared {
    /// None until the first load finishes.
    list: Option<Vec<Service>>,
    /// What's being done right now, e.g. "Restarting bluetooth…".
    busy: Option<String>,
    error: Option<String>,
}

enum Action {
    Refresh,
    Control(String, bool, Verb),
}

pub struct ServicesTab {
    shared: Arc<Mutex<Shared>>,
    requested: bool,
    filter: String,
    show: Show,
    sort: SortBy,
    descending: bool,
    /// (unit, system manager?)
    selected: Option<(String, bool)>,
}

impl ServicesTab {
    pub fn new() -> Self {
        Self {
            shared: Arc::default(),
            requested: false,
            filter: String::new(),
            show: Show::All,
            sort: SortBy::Name,
            descending: false,
            selected: None,
        }
    }

    /// Runs `action` and then a reload on a background thread.
    fn run(&mut self, ctx: &egui::Context, action: Action) {
        self.requested = true;
        let busy = match &action {
            Action::Refresh => "Loading…".to_owned(),
            Action::Control(unit, _, verb) => {
                let doing = match verb {
                    Verb::Start => "Starting",
                    Verb::Stop => "Stopping",
                    Verb::Restart => "Restarting",
                };
                format!("{doing} {}…", unit.trim_end_matches(".service"))
            }
        };
        {
            let mut s = self.shared.lock().unwrap();
            (s.busy, s.error) = (Some(busy), None);
        }
        let (shared, ctx) = (Arc::clone(&self.shared), ctx.clone());
        std::thread::spawn(move || {
            let result = match action {
                Action::Refresh => Ok(()),
                Action::Control(unit, system, verb) => systemd::control(&unit, system, verb),
            };
            let mut list = systemd::services(true);
            list.extend(systemd::services(false));
            let mut s = shared.lock().unwrap();
            (s.list, s.busy, s.error) = (Some(list), None, result.err());
            drop(s);
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if !self.requested {
            self.run(ui.ctx(), Action::Refresh);
        }
        let mut action = None;
        // Draw under the lock, act after releasing it: `run` takes the same lock.
        {
            let shared = Arc::clone(&self.shared);
            let shared = shared.lock().unwrap();
            let needle = self.filter.to_lowercase();
            let mut rows: Vec<&Service> = shared
                .list
                .iter()
                .flatten()
                .filter(|s| {
                    self.show.includes(s)
                        && (needle.is_empty()
                            || s.unit.to_lowercase().contains(&needle)
                            || s.description.to_lowercase().contains(&needle))
                })
                .collect();
            sort(&mut rows, self.sort, self.descending);
            let selected = self.selected.as_ref().and_then(|(unit, system)| {
                rows.iter()
                    .find(|s| &s.unit == unit && s.system == *system)
                    .copied()
            });
            let idle = shared.busy.is_none();

            egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Search services")
                            .desired_width(220.0),
                    );
                    if ui.add_enabled(idle, egui::Button::new("Refresh")).clicked() {
                        action = Some(Action::Refresh);
                    }
                    if let Some(list) = &shared.list {
                        for (show, label) in [
                            (Show::All, "All"),
                            (Show::Running, "Running"),
                            (Show::Failed, "Failed"),
                            (Show::Stopped, "Stopped"),
                        ] {
                            let count = list.iter().filter(|s| show.includes(s)).count();
                            ui.selectable_value(&mut self.show, show, format!("{label} {count}"));
                        }
                    }
                    if let Some(busy) = &shared.busy {
                        ui.spinner();
                        ui.weak(busy);
                    }
                    if let Some(error) = &shared.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Right-to-left, so the buttons read Start, Stop, Restart.
                        for verb in [Verb::Restart, Verb::Stop, Verb::Start] {
                            let allowed = idle && selected.is_some_and(|s| can(s, verb));
                            if ui
                                .add_enabled(allowed, egui::Button::new(verb.label()))
                                .clicked()
                                && let Some(s) = selected
                            {
                                action = Some(Action::Control(s.unit.clone(), s.system, verb));
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                if shared.list.is_none() {
                    return;
                }
                let (sort, descending) = (&mut self.sort, &mut self.descending);
                if let Some(a) = table(
                    ui,
                    &rows,
                    selected,
                    idle,
                    &mut self.selected,
                    sort,
                    descending,
                ) {
                    action = Some(a);
                }
            });
        }
        if let Some(action) = action {
            self.run(ui.ctx(), action);
        }
    }
}

/// Ties fall back to name (then system before user), so equal rows keep a stable order.
fn sort(rows: &mut [&Service], by: SortBy, descending: bool) {
    // Problems first, then what's running, then transitions, then stopped.
    let rank = |s: &Service| match s.active.as_str() {
        "failed" => 0,
        "active" | "reloading" => 1,
        "activating" | "deactivating" => 2,
        _ => 3,
    };
    rows.sort_by(|a, b| {
        let lower = |s: &str| s.to_lowercase();
        let order = match by {
            SortBy::Name => Ordering::Equal,
            SortBy::Description => lower(&a.description).cmp(&lower(&b.description)),
            SortBy::Type => b.system.cmp(&a.system),
            SortBy::State => rank(a).cmp(&rank(b)).then_with(|| a.sub.cmp(&b.sub)),
            SortBy::Startup => a.file_state.cmp(&b.file_state),
            // Services without a PID (not running) after the ones with one.
            SortBy::Pid => a
                .main_pid
                .unwrap_or(u32::MAX)
                .cmp(&b.main_pid.unwrap_or(u32::MAX)),
        }
        .then_with(|| lower(&a.unit).cmp(&lower(&b.unit)))
        .then(b.system.cmp(&a.system));
        if descending { order.reverse() } else { order }
    });
}

/// Whether `verb` makes sense for `s` right now.
fn can(s: &Service, verb: Verb) -> bool {
    match verb {
        Verb::Start => !s.running() && s.file_state.as_deref() != Some("masked"),
        Verb::Stop | Verb::Restart => s.running(),
    }
}

fn table(
    ui: &mut egui::Ui,
    rows: &[&Service],
    selected: Option<&Service>,
    idle: bool,
    selection: &mut Option<(String, bool)>,
    sort: &mut SortBy,
    descending: &mut bool,
) -> Option<Action> {
    let mut action = None;
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    egui::ScrollArea::horizontal().show(ui, |ui| {
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(230.0).at_least(120.0).clip(true))
            .column(Column::initial(300.0).at_least(120.0).clip(true))
            .column(Column::initial(70.0).at_least(50.0))
            .column(Column::initial(140.0).at_least(90.0).clip(true))
            .column(Column::initial(90.0).at_least(60.0).clip(true))
            .column(Column::initial(70.0).at_least(50.0))
            .header(24.0, |mut header| {
                for (label, by) in COLUMNS {
                    header.col(|ui| {
                        let sorted = (*sort == by).then_some(*descending);
                        if table::sort_header(ui, label, sorted, by == SortBy::Pid).clicked() {
                            table::toggle_sort(sort, descending, by, false);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, rows.len(), |mut row| {
                    let s = rows[row.index()];
                    row.set_selected(selected.is_some_and(|sel| std::ptr::eq(sel, s)));
                    let failed = s.active == "failed";
                    let text = |ui: &mut egui::Ui, t: &str| {
                        if failed {
                            ui.colored_label(ui.visuals().error_fg_color, t)
                        } else if s.running() {
                            ui.label(t)
                        } else {
                            ui.weak(t)
                        }
                    };
                    row.col(|ui| {
                        text(ui, s.name());
                    });
                    row.col(|ui| {
                        text(ui, &s.description).on_hover_text(&s.description);
                    });
                    row.col(|ui| {
                        text(ui, if s.system { "System" } else { "User" });
                    });
                    row.col(|ui| {
                        text(ui, &format!("{} ({})", s.active, s.sub));
                    });
                    row.col(|ui| {
                        text(ui, s.file_state.as_deref().unwrap_or("transient"));
                    });
                    row.col(|ui| {
                        if let Some(pid) = s.main_pid {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                text(ui, &pid.to_string())
                            });
                        }
                    });

                    let response = row.response();
                    if response.clicked() || response.secondary_clicked() {
                        *selection = Some((s.unit.clone(), s.system));
                    }
                    response.context_menu(|ui| {
                        for verb in [Verb::Start, Verb::Stop, Verb::Restart] {
                            let hint = if s.system {
                                "Asks for your password"
                            } else {
                                ""
                            };
                            let button = ui
                                .add_enabled(idle && can(s, verb), egui::Button::new(verb.label()));
                            if button.on_hover_text(hint).clicked() {
                                action = Some(Action::Control(s.unit.clone(), s.system, verb));
                            }
                        }
                    });
                });
            });
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(unit: &str, active: &str, sub: &str, pid: Option<u32>) -> Service {
        Service {
            unit: unit.into(),
            system: true,
            description: String::new(),
            loaded: true,
            active: active.into(),
            sub: sub.into(),
            file_state: Some("enabled".into()),
            file: None,
            main_pid: pid,
        }
    }

    #[test]
    fn state_sort_puts_problems_first_and_filters_split_cleanly() {
        let list = [
            svc("b.service", "inactive", "dead", None),
            svc("a.service", "active", "running", Some(900)),
            svc("c.service", "failed", "failed", None),
            svc("d.service", "activating", "start", Some(50)),
        ];
        let mut rows: Vec<&Service> = list.iter().collect();
        let units = |rows: &[&Service]| rows.iter().map(|s| &s.unit[..1]).collect::<String>();

        sort(&mut rows, SortBy::State, false);
        assert_eq!(units(&rows), "cadb");
        sort(&mut rows, SortBy::Pid, false);
        assert_eq!(units(&rows), "dabc", "no PID sorts last, ties by name");
        sort(&mut rows, SortBy::Name, true);
        assert_eq!(units(&rows), "dcba");

        let count = |show: Show| list.iter().filter(|s| show.includes(s)).count();
        assert_eq!(
            (
                count(Show::Running),
                count(Show::Failed),
                count(Show::Stopped)
            ),
            (2, 1, 1)
        );
        assert_eq!(
            count(Show::Running) + count(Show::Failed) + count(Show::Stopped),
            count(Show::All)
        );
    }
}
