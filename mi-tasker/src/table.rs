//! Pieces shared by the tables.

use eframe::egui::{self, Align, Layout, RichText};

/// A clickable column header; `sorted` is `Some(descending)` on the column being sorted by,
/// which gets a ⏷/⏶ arrow. Number columns are right-aligned like their values.
pub fn sort_header(
    ui: &mut egui::Ui,
    label: &str,
    sorted: Option<bool>,
    right: bool,
) -> egui::Response {
    let arrow = match sorted {
        Some(true) => " ⏷",
        Some(false) => " ⏶",
        None => "",
    };
    let button = egui::Button::new(RichText::new(format!("{label}{arrow}")).strong()).frame(false);
    if right {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(button))
            .inner
    } else {
        ui.add(button)
    }
}

/// Clicking a header sorts by it; clicking it again flips the direction. A new column starts
/// with `default_descending` (biggest first suits numbers, A→Z suits text).
pub fn toggle_sort<T: PartialEq>(
    sort: &mut T,
    descending: &mut bool,
    by: T,
    default_descending: bool,
) {
    if *sort == by {
        *descending = !*descending;
    } else {
        (*sort, *descending) = (by, default_descending);
    }
}
