//! User settings, saved to `$XDG_CONFIG_HOME/mi-filer/settings` (key=value lines; one
//! `exclude=` line per exclusion).

use std::sync::Arc;

use eframe::egui;
use mi_kit::config;
use mi_kit::theme::{Theme, ThemeChoice};

pub const APP: &str = "mi-filer";

/// Left out until the user changes the list: build output, packages, history and caches,
/// which are many files nobody looks for by name, and btrfs snapshots (copies of everything).
pub const DEFAULT_EXCLUSIONS: [&str; 5] =
    ["node_modules", "target", ".git", ".cache", "/.snapshots"];

pub struct Settings {
    /// Shared with the desktop-theme watcher.
    pub theme: Arc<Theme>,
    /// Look for a newer release when the app starts.
    pub check_updates: bool,
    /// Folder names, or paths starting with `/` or `~/`, the scan leaves out.
    pub exclusions: Vec<String>,
}

impl Settings {
    /// Saved settings, or the defaults where missing or unreadable.
    pub fn load() -> Self {
        let (theme, check_updates, exclusions) = parse(&config::load_settings(APP));
        Self {
            theme: Arc::new(Theme::new(theme)),
            check_updates,
            exclusions,
        }
    }

    pub fn set_theme(&self, ctx: &egui::Context, choice: ThemeChoice) {
        self.theme.set_choice(ctx, choice);
        self.save();
    }

    pub fn save(&self) {
        config::save_settings(
            APP,
            &format(self.theme.choice(), self.check_updates, &self.exclusions),
        );
    }
}

fn format(theme: ThemeChoice, check_updates: bool, exclusions: &[String]) -> String {
    let mut text = format!("theme={}\ncheck_updates={check_updates}\n", theme.key());
    for item in exclusions {
        text += &format!("exclude={item}\n");
    }
    // An empty list stays empty rather than going back to the defaults.
    if exclusions.is_empty() {
        text += "exclude=\n";
    }
    text
}

/// Unknown keys and values (from older or newer versions) fall back to defaults.
fn parse(text: &str) -> (ThemeChoice, bool, Vec<String>) {
    let (mut theme, mut check_updates) = (ThemeChoice::System, true);
    let mut exclusions: Option<Vec<String>> = None;
    for (key, value) in config::entries(text) {
        match key {
            "theme" => theme = ThemeChoice::from_key(value).unwrap_or(theme),
            "check_updates" => check_updates = value.parse().unwrap_or(check_updates),
            "exclude" => {
                let list = exclusions.get_or_insert_default();
                if !value.is_empty() {
                    list.push(value.to_owned());
                }
            }
            _ => {}
        }
    }
    let exclusions = exclusions.unwrap_or_else(|| DEFAULT_EXCLUSIONS.map(String::from).to_vec());
    (theme, check_updates, exclusions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_file_round_trip_defaults_and_an_emptied_list() {
        let list = vec!["node_modules".to_owned(), "/var/lib/docker".to_owned()];
        let text = format(ThemeChoice::Light, false, &list);
        assert_eq!(parse(&text), (ThemeChoice::Light, false, list));
        let defaults = DEFAULT_EXCLUSIONS.map(String::from).to_vec();
        assert_eq!(parse(""), (ThemeChoice::System, true, defaults), "defaults");
        assert_eq!(
            parse(&format(ThemeChoice::Dark, true, &[])).2,
            Vec::<String>::new(),
            "emptied"
        );
        assert_eq!(
            parse("theme=purple\ncheck_updates=no\nsize=9\n").0,
            ThemeChoice::System
        );
    }
}
