//! User settings: theme and refresh interval. Shared live with the sampler and the desktop-theme
//! watcher, and saved to `$XDG_CONFIG_HOME/mi-tasker/settings` (key=value lines).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use eframe::egui;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ThemeChoice {
    /// Follow the desktop, live.
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }
}

/// Refresh intervals offered, in milliseconds.
pub const REFRESH_CHOICES: [u64; 4] = [500, 1000, 2000, 5000];

pub struct Settings {
    theme: AtomicU8,
    refresh_ms: AtomicU64,
    /// The theme the desktop last asked for; applied whenever the choice is System.
    system_theme: Mutex<Option<egui::Theme>>,
}

impl Settings {
    /// Saved settings, or the defaults (System theme, 1 s) where missing or unreadable.
    pub fn load() -> Self {
        let text = path()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default();
        let (theme, refresh_ms) = parse(&text);
        Self {
            theme: AtomicU8::new(theme as u8),
            refresh_ms: AtomicU64::new(refresh_ms),
            system_theme: Mutex::new(None),
        }
    }

    pub fn theme(&self) -> ThemeChoice {
        ThemeChoice::ALL[self.theme.load(Ordering::Relaxed) as usize]
    }

    pub fn refresh(&self) -> Duration {
        Duration::from_millis(self.refresh_ms.load(Ordering::Relaxed))
    }

    pub fn set_theme(&self, ctx: &egui::Context, choice: ThemeChoice) {
        self.theme.store(choice as u8, Ordering::Relaxed);
        self.apply_theme(ctx);
        self.save();
    }

    pub fn set_refresh(&self, ms: u64) {
        self.refresh_ms.store(ms, Ordering::Relaxed);
        self.save();
    }

    /// Called by the desktop-theme watcher; only takes effect while the choice is System.
    pub fn system_theme_changed(&self, ctx: &egui::Context, theme: Option<egui::Theme>) {
        *self.system_theme.lock().unwrap() = theme;
        if self.theme() == ThemeChoice::System {
            self.apply_theme(ctx);
            ctx.request_repaint();
        }
    }

    pub fn apply_theme(&self, ctx: &egui::Context) {
        match self.theme() {
            ThemeChoice::Light => ctx.set_theme(egui::Theme::Light),
            ThemeChoice::Dark => ctx.set_theme(egui::Theme::Dark),
            // Desktop didn't say (no portal): let egui pick its default.
            ThemeChoice::System => match *self.system_theme.lock().unwrap() {
                Some(theme) => ctx.set_theme(theme),
                None => ctx.set_theme(egui::ThemePreference::System),
            },
        }
    }

    /// Best effort: a failed save only means the choice isn't remembered next time.
    fn save(&self) {
        let Some(path) = path() else { return };
        let text = format!(
            "theme={}\nrefresh_ms={}\n",
            self.theme().key(),
            self.refresh_ms.load(Ordering::Relaxed)
        );
        let Some(dir) = path.parent() else { return };
        // Write then rename, so a crash never leaves a half-written file.
        let tmp = dir.join(".settings.tmp");
        let _ = fs::create_dir_all(dir)
            .and_then(|()| fs::write(&tmp, text))
            .and_then(|()| fs::rename(&tmp, &path));
    }
}

fn path() -> Option<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("mi-tasker/settings"))
}

/// Unknown keys and values (from older or newer versions) fall back to defaults.
fn parse(text: &str) -> (ThemeChoice, u64) {
    let (mut theme, mut refresh_ms) = (ThemeChoice::System, 1000);
    for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
        match key.trim() {
            "theme" => theme = ThemeChoice::from_key(value.trim()).unwrap_or(theme),
            "refresh_ms" => {
                refresh_ms = value
                    .trim()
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
    fn fixed_theme_ignores_the_desktop_until_system_is_chosen() {
        let ctx = egui::Context::default();
        // Built directly: `set_theme` would save to the real config file.
        let settings = Settings {
            theme: AtomicU8::new(ThemeChoice::Light as u8),
            refresh_ms: AtomicU64::new(1000),
            system_theme: Mutex::new(None),
        };
        settings.apply_theme(&ctx);
        settings.system_theme_changed(&ctx, Some(egui::Theme::Dark));
        assert_eq!(
            ctx.theme(),
            egui::Theme::Light,
            "desktop change ignored while Light is chosen"
        );

        settings
            .theme
            .store(ThemeChoice::System as u8, Ordering::Relaxed);
        settings.apply_theme(&ctx);
        assert_eq!(
            ctx.theme(),
            egui::Theme::Dark,
            "System picks up the remembered desktop theme"
        );
        settings.system_theme_changed(&ctx, Some(egui::Theme::Light));
        assert_eq!(ctx.theme(), egui::Theme::Light, "and follows it live");
    }

    #[test]
    fn graph_span_follows_the_interval() {
        assert_eq!(history_span(Duration::from_millis(500)), "30 seconds");
        assert_eq!(history_span(Duration::from_secs(1)), "60 seconds");
        assert_eq!(history_span(Duration::from_secs(2)), "2 minutes");
        assert_eq!(history_span(Duration::from_secs(5)), "5 minutes");
    }
}
