mod cpu;
mod dirsize;
mod disk;
mod diskspace;
mod gpu;
mod launch;
mod memory;
mod net;
mod processes;
mod procs;
mod sampler;
mod services;
mod settings;
mod startup;
mod systemd;
mod table;
mod usage;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use mi_kit::theme::{self, ThemeChoice};
use mi_kit::update::Updates;
use mi_kit::widgets;

use settings::{REFRESH_CHOICES, Settings};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("mi-tasker")
            .with_app_id("mi-tasker")
            .with_inner_size([1000.0, 680.0])
            .with_min_inner_size([720.0, 460.0]),
        ..Default::default()
    };
    eframe::run_native(
        "mi-tasker",
        options,
        Box::new(|cc| {
            let settings = Arc::new(Settings::load());
            theme::small_corners(&cc.egui_ctx);
            theme::solid_scroll_bars(&cc.egui_ctx);
            widgets::add_icons(&cc.egui_ctx);
            // Light/Dark apply now; System waits for the portal below (egui's default meanwhile).
            settings.theme.apply(&cc.egui_ctx);
            theme::follow_system(&cc.egui_ctx, Arc::clone(&settings.theme));
            // Selectable labels take the click (and show a text cursor), so table rows could
            // only be clicked between the words. Opt in per label where copying is useful.
            cc.egui_ctx
                .all_styles_mut(|style| style.interaction.selectable_labels = false);
            let updates = Updates::new("mi-tasker", env!("CARGO_PKG_VERSION"));
            if settings.check_updates() {
                updates.check(&cc.egui_ctx);
            }
            Ok(Box::new(App::new(&cc.egui_ctx, settings, updates)))
        }),
    )
}

/// The settings window; returns whether it stays open. Changes apply and save immediately.
fn settings_modal(ctx: &egui::Context, settings: &Settings, updates: &Updates) -> bool {
    widgets::settings_modal(ctx, |ui| {
        egui::Grid::new("settings_grid")
            .num_columns(2)
            .spacing([20.0, 12.0])
            .show(ui, |ui| {
                ui.label("Theme");
                ui.horizontal(|ui| {
                    for choice in ThemeChoice::ALL {
                        if ui
                            .selectable_label(settings.theme.choice() == choice, choice.label())
                            .clicked()
                        {
                            settings.set_theme(ui.ctx(), choice);
                        }
                    }
                });
                ui.end_row();
                ui.label("Refresh interval");
                ui.horizontal(|ui| {
                    for ms in REFRESH_CHOICES {
                        let label = format!("{} s", ms as f32 / 1000.0);
                        if ui
                            .selectable_label(
                                settings.refresh().as_millis() == u128::from(ms),
                                label,
                            )
                            .clicked()
                        {
                            settings.set_refresh(ms);
                        }
                    }
                });
                ui.end_row();
                ui.label("Updates");
                let mut on = settings.check_updates();
                if ui.checkbox(&mut on, "Check for update on start").changed() {
                    settings.set_check_updates(on);
                    if on {
                        updates.check(ui.ctx());
                    }
                }
                ui.end_row();
            });
        ui.add_space(6.0);
        ui.weak(format!(
            "Graphs show the last {}.",
            settings::history_span(settings.refresh())
        ));
    })
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Tab {
    #[default]
    Usage,
    Processes,
    Startup,
    Services,
    DiskSpace,
}

struct App {
    tab: Tab,
    usage: usage::UsageTab,
    processes: processes::ProcessesTab,
    startup: startup::StartupTab,
    services: services::ServicesTab,
    disk_space: diskspace::DiskSpaceTab,
    /// Tells the sampler whether per-process memory is on screen.
    processes_visible: Arc<AtomicBool>,
    settings: Arc<Settings>,
    settings_open: bool,
    updates: Updates,
}

impl App {
    fn new(ctx: &egui::Context, settings: Arc<Settings>, updates: Updates) -> Self {
        let processes_visible = Arc::new(AtomicBool::new(false));
        let stats = sampler::spawn(
            ctx.clone(),
            processes_visible.clone(),
            Arc::clone(&settings),
        );
        Self {
            tab: Tab::default(),
            usage: usage::UsageTab::new(stats.clone(), Arc::clone(&settings)),
            processes: processes::ProcessesTab::new(stats.clone(), Arc::clone(&settings)),
            disk_space: diskspace::DiskSpaceTab::new(stats),
            startup: startup::StartupTab::new(),
            services: services::ServicesTab::new(),
            processes_visible,
            settings,
            settings_open: false,
            updates,
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.updates.restart_on_exit(std::iter::empty::<&str>());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("tabs").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Usage, "Usage");
                ui.selectable_value(&mut self.tab, Tab::Processes, "Processes");
                ui.selectable_value(&mut self.tab, Tab::Startup, "Startup");
                ui.selectable_value(&mut self.tab, Tab::Services, "Services");
                ui.selectable_value(&mut self.tab, Tab::DiskSpace, "Disk space");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::gear_button(ui).on_hover_text("Settings").clicked() {
                        self.settings_open = true;
                    }
                    self.updates.version_label(ui);
                });
            });
            ui.add_space(2.0);
        });
        if self.settings_open {
            self.settings_open = settings_modal(ui.ctx(), &self.settings, &self.updates);
        }
        if self.updates.show(ui.ctx()) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }

        self.processes_visible
            .store(self.tab == Tab::Processes, Ordering::Relaxed);
        match self.tab {
            Tab::Usage => self.usage.show(ui),
            Tab::Processes => self.processes.show(ui),
            Tab::Startup => self.startup.show(ui),
            Tab::Services => self.services.show(ui),
            Tab::DiskSpace => self.disk_space.show(ui),
        }
    }
}
