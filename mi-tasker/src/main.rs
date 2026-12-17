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
use zbus::zvariant::OwnedValue;

use settings::{REFRESH_CHOICES, Settings, ThemeChoice};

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
            // Light/Dark apply now; System waits for the portal below (egui's default meanwhile).
            settings.apply_theme(&cc.egui_ctx);
            follow_system_theme(&cc.egui_ctx, Arc::clone(&settings));
            // Selectable labels take the click (and show a text cursor), so table rows could
            // only be clicked between the words. Opt in per label where copying is useful.
            cc.egui_ctx
                .all_styles_mut(|style| style.interaction.selectable_labels = false);
            Ok(Box::new(App::new(&cc.egui_ctx, settings)))
        }),
    )
}

const APPEARANCE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME: &str = "color-scheme";

/// winit reports no system theme on Linux, so read it from the XDG desktop portal
/// and keep following its SettingChanged signal on a background thread. `settings` decides
/// whether the desktop's theme is used (choice "System") or only remembered.
fn follow_system_theme(ctx: &egui::Context, settings: Arc<Settings>) {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return;
    };
    let Ok(portal) = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    ) else {
        return;
    };
    // Subscribe before reading so a change in between isn't lost.
    let changes = portal.receive_signal("SettingChanged");
    let initial = portal
        .call("ReadOne", &(APPEARANCE, COLOR_SCHEME))
        .ok()
        .and_then(theme_from);
    settings.system_theme_changed(ctx, initial);
    let Ok(changes) = changes else { return };
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        for msg in changes {
            let Ok((namespace, key, value)) =
                msg.body().deserialize::<(String, String, OwnedValue)>()
            else {
                continue;
            };
            if namespace == APPEARANCE && key == COLOR_SCHEME {
                settings.system_theme_changed(&ctx, theme_from(value));
            }
        }
    });
}

fn theme_from(color_scheme: OwnedValue) -> Option<egui::Theme> {
    // 0 = no preference, 1 = prefer dark, 2 = prefer light
    match u32::try_from(color_scheme).ok()? {
        1 => Some(egui::Theme::Dark),
        2 => Some(egui::Theme::Light),
        _ => None,
    }
}

/// A simple outline gear, drawn rather than taken from a font so it looks the same everywhere.
fn gear_button(ui: &mut egui::Ui) -> egui::Response {
    use std::f32::consts::{PI, TAU};
    const SIZE: f32 = 18.0;
    const TEETH: usize = 8;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(SIZE, SIZE), egui::Sense::click());
    let stroke = egui::Stroke::new(1.4, ui.style().interact(&response).fg_stroke.color);
    let (center, outer, inner) = (rect.center(), SIZE * 0.48, SIZE * 0.36);
    // Each tooth is a trapezoid: wide at the body, narrower at the tip.
    let tip = PI / TEETH as f32 * 0.45;
    let points = (0..TEETH)
        .flat_map(|i| {
            let a = i as f32 * TAU / TEETH as f32;
            [
                (a - tip * 1.4, inner),
                (a - tip, outer),
                (a + tip, outer),
                (a + tip * 1.4, inner),
            ]
        })
        .map(|(angle, r)| center + r * egui::vec2(angle.cos(), angle.sin()))
        .collect();
    let painter = ui.painter();
    painter.add(egui::Shape::closed_line(points, stroke));
    painter.circle_stroke(center, SIZE * 0.15, stroke);
    response
}

/// The settings window; returns whether it stays open. Changes apply and save immediately.
fn settings_modal(ctx: &egui::Context, settings: &Settings) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
        ui.set_width(340.0);
        ui.heading("Settings");
        ui.add_space(10.0);
        egui::Grid::new("settings_grid")
            .num_columns(2)
            .spacing([20.0, 12.0])
            .show(ui, |ui| {
                ui.label("Theme");
                ui.horizontal(|ui| {
                    for choice in ThemeChoice::ALL {
                        if ui
                            .selectable_label(settings.theme() == choice, choice.label())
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
            });
        ui.add_space(6.0);
        ui.weak(format!(
            "Graphs show the last {}.",
            settings::history_span(settings.refresh())
        ));
        ui.add_space(10.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = ui.button("Close").clicked();
        });
    });
    !(close || modal.should_close())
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
}

impl App {
    fn new(ctx: &egui::Context, settings: Arc<Settings>) -> Self {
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
        }
    }
}

impl eframe::App for App {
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
                    if gear_button(ui).on_hover_text("Settings").clicked() {
                        self.settings_open = true;
                    }
                    ui.label(
                        egui::RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                            .small()
                            .weak(),
                    );
                });
            });
            ui.add_space(2.0);
        });
        if self.settings_open {
            self.settings_open = settings_modal(ui.ctx(), &self.settings);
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
