//! User settings: theme and refresh interval. Shared live with the sampler and the desktop-theme
//! watcher, and saved to `$XDG_CONFIG_HOME/mi-tasker/settings` (key=value lines).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eframe::egui;
use mi_kit::config;
use mi_kit::theme::{Theme, ThemeChoice};

const APP: &str = "mi-tasker";

/// Refresh intervals offered, in milliseconds.
pub const REFRESH_CHOICES: [u64; 4] = [500, 1000, 2000, 5000];

pub struct Settings {
    /// Shared with the desktop-theme watcher.
    pub theme: Arc<Theme>,
    refresh_ms: AtomicU64,
}

impl Settings {
    /// Saved settings, or the defaults (System theme, 1 s) where missing or unreadable.
    pub fn load() -> Self {
        let (theme, refresh_ms) = parse(&config::load_settings(APP));
        Self {
            theme: Arc::new(Theme::new(theme)),
            refresh_ms: AtomicU64::new(refresh_ms),
        }
    }

    pub fn refresh(&self) -> Duration {
        Duration::from_millis(self.refresh_ms.load(Ordering::Relaxed))
    }

    pub fn set_theme(&self, ctx: &egui::Context, choice: ThemeChoice) {
        self.theme.set_choice(ctx, choice);
        self.save();
    }

    pub fn set_refresh(&self, ms: u64) {
        self.refresh_ms.store(ms, Ordering::Relaxed);
        self.save();
    }

    fn save(&self) {
        config::save_settings(
            APP,
            &format!(
                "theme={}\nrefresh_ms={}\n",
                self.theme.choice().key(),
                self.refresh_ms.load(Ordering::Relaxed)
            ),
        );
    }
}

/// Unknown keys and values (from older or newer versions) fall back to defaults.
fn parse(text: &str) -> (ThemeChoice, u64) {
    let (mut theme, mut refresh_ms) = (ThemeChoice::System, 1000);
    for (key, value) in config::entries(text) {
        match key {
            "theme" => theme = ThemeChoice::from_key(value).unwrap_or(theme),
            "refresh_ms" => {
                refresh_ms = value
                    .parse()
                    .ok()
                    .filter(|ms| REFRESH_CHOICES.contains(ms))
                    .unwrap_or(refresh_ms)
            }
            _ => {}
        }
    }
    (theme, refresh_ms)
}

/// How long the 60-sample graphs span at this interval, e.g. "60 seconds", "5 minutes".
pub fn history_span(refresh: Duration) -> String {
    let secs = refresh.as_secs_f32() * crate::sampler::HISTORY as f32;
    if secs < 120.0 {
        format!("{secs:.0} seconds")
    } else {
        format!("{:.0} minutes", secs / 60.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_file_round_trip_and_bad_values() {
        assert_eq!(
            parse("theme=light\nrefresh_ms=2000\n"),
            (ThemeChoice::Light, 2000)
        );
        assert_eq!(parse(""), (ThemeChoice::System, 1000), "defaults");
        // A hand-edited or future file must not yield an interval the app doesn't offer.
        assert_eq!(
            parse("theme=purple\nrefresh_ms=7\nsomething=else\n"),
            (ThemeChoice::System, 1000)
        );
        assert_eq!(parse(" theme = dark \n"), (ThemeChoice::Dark, 1000));
    }

    #[test]
    fn graph_span_follows_the_interval() {
        assert_eq!(history_span(Duration::from_millis(500)), "30 seconds");
        assert_eq!(history_span(Duration::from_secs(1)), "60 seconds");
        assert_eq!(history_span(Duration::from_secs(2)), "2 minutes");
        assert_eq!(history_span(Duration::from_secs(5)), "5 minutes");
    }
}
