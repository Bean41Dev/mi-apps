//! User settings, saved to `$XDG_CONFIG_HOME/mi-painter/settings` (key=value lines).

use std::sync::Arc;

use eframe::egui;
use mi_kit::config;
use mi_kit::theme::{Theme, ThemeChoice};

const APP: &str = "mi-painter";

pub struct Settings {
    /// Shared with the desktop-theme watcher.
    pub theme: Arc<Theme>,
    /// Look for a newer release when the app starts.
    pub check_updates: bool,
}

impl Settings {
    /// Saved settings, or the defaults where missing or unreadable.
    pub fn load() -> Self {
        let (theme, check_updates) = parse(&config::load_settings(APP));
        Self {
            theme: Arc::new(Theme::new(theme)),
            check_updates,
        }
    }

    pub fn set_theme(&self, ctx: &egui::Context, choice: ThemeChoice) {
        self.theme.set_choice(ctx, choice);
        self.save();
    }

    pub fn save(&self) {
        let text = format!(
            "theme={}\ncheck_updates={}\n",
            self.theme.choice().key(),
            self.check_updates
        );
        config::save_settings(APP, &text);
    }
}

/// Unknown keys and values (from older or newer versions) fall back to defaults.
fn parse(text: &str) -> (ThemeChoice, bool) {
    let (mut theme, mut check_updates) = (ThemeChoice::System, true);
    for (key, value) in config::entries(text) {
        match key {
            "theme" => theme = ThemeChoice::from_key(value).unwrap_or(theme),
            "check_updates" => check_updates = value.parse().unwrap_or(check_updates),
            _ => {}
        }
    }
    (theme, check_updates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_file_round_trip_and_bad_values() {
        assert_eq!(
            parse("theme=light\ncheck_updates=false\n"),
            (ThemeChoice::Light, false)
        );
        assert_eq!(parse(""), (ThemeChoice::System, true), "defaults");
        assert_eq!(
            parse("theme=purple\ncheck_updates=no\nsize=9\n"),
            (ThemeChoice::System, true)
        );
    }
}
