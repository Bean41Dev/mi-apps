//! Small widgets every app's chrome uses.

use eframe::egui;

/// A simple outline gear, drawn rather than taken from a font so it looks the same everywhere.
pub fn gear_button(ui: &mut egui::Ui) -> egui::Response {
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
