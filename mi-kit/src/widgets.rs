//! Small widgets every app's chrome uses.

use eframe::egui;

/// [Phosphor](https://phosphoricons.com) icons (Regular), usable in any text once
/// [`add_icons`] ran: `icon::GEAR`.
pub use egui_phosphor::regular as icon;

/// Adds the Phosphor icon font, as a fallback after the text font.
pub fn add_icons(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
}

pub fn gear_button(ui: &mut egui::Ui) -> egui::Response {
    let gear = egui::RichText::new(icon::GEAR_SIX).size(18.0);
    ui.add(egui::Button::new(gear).frame_when_inactive(false))
}

/// The Settings window: heading, `contents`, then a Close button. Returns whether it stays
/// open (false after Close, Esc or a click outside).
pub fn settings_modal(ctx: &egui::Context, contents: impl FnOnce(&mut egui::Ui)) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
        ui.set_width(340.0);
        ui.heading("Settings");
        ui.add_space(10.0);
        contents(ui);
        ui.add_space(10.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = ui.button("Close").clicked();
        });
    });
    !(close || modal.should_close())
}
