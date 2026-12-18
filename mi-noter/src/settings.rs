//! User settings, saved to `$XDG_CONFIG_HOME/mi-noter/settings` (key=value lines).

use std::sync::Arc;

use eframe::egui;
use mi_kit::config;
use mi_kit::theme::{Theme, ThemeChoice};

const APP: &str = "mi-noter";

pub const FONT_SIZES: std::ops::RangeInclusive<f32> = 8.0..=32.0;
pub const TAB_WIDTHS: [usize; 3] = [2, 4, 8];

pub struct Settings {
    /// Shared with the desktop-theme watcher.
    pub theme: Arc<Theme>,
    pub font_size: f32,
    pub tab_width: usize,
    /// Tab key inserts spaces instead of a tab character.
    pub insert_spaces: bool,
    /// Look for a newer release when the app starts.
    pub check_updates: bool,
    /// How many files File > Open Recent lists (0 to `recent::MAX`).
    pub recent_files: usize,
    /// View > Word Wrap.
    pub word_wrap: bool,
    /// View > Show Whitespace.
    pub show_whitespace: bool,
}

#[derive(Debug, PartialEq)]
struct Values {
    theme: ThemeChoice,
    font_size: f32,
    tab_width: usize,
    insert_spaces: bool,
    check_updates: bool,
    recent_files: usize,
    word_wrap: bool,
    show_whitespace: bool,
}

impl Settings {
    pub fn load() -> Self {
        let v = parse(&config::load_settings(APP));
        Self {
            theme: Arc::new(Theme::new(v.theme)),
            font_size: v.font_size,
            tab_width: v.tab_width,
            insert_spaces: v.insert_spaces,
            check_updates: v.check_updates,
            recent_files: v.recent_files,
            word_wrap: v.word_wrap,
            show_whitespace: v.show_whitespace,
        }
    }

    pub fn set_theme(&self, ctx: &egui::Context, choice: ThemeChoice) {
        self.theme.set_choice(ctx, choice);
        self.save();
    }

    /// Best effort: a failed save only means the choice isn't remembered next time.
    pub fn save(&self) {
        let text = format!(
            "theme={}\nfont_size={}\ntab_width={}\ninsert_spaces={}\ncheck_updates={}\n\
             recent_files={}\nword_wrap={}\nshow_whitespace={}\n",
            self.theme.choice().key(),
            self.font_size,
            self.tab_width,
            self.insert_spaces,
            self.check_updates,
            self.recent_files,
            self.word_wrap,
            self.show_whitespace
        );
        config::save_settings(APP, &text);
    }
}

/// Unknown keys and values (from older or newer versions) fall back to defaults.
fn parse(text: &str) -> Values {
    let mut v = Values {
        theme: ThemeChoice::System,
        font_size: 14.0,
        tab_width: 4,
        insert_spaces: true,
        check_updates: true,
        recent_files: 20,
        word_wrap: false,
        show_whitespace: false,
    };
    for (key, value) in config::entries(text) {
        match key {
            "theme" => v.theme = ThemeChoice::from_key(value).unwrap_or(v.theme),
            "font_size" => {
                v.font_size = value
                    .parse()
                    .ok()
                    .filter(|s| FONT_SIZES.contains(s))
                    .unwrap_or(v.font_size)
            }
            "tab_width" => {
                v.tab_width = value
                    .parse()
                    .ok()
                    .filter(|w| TAB_WIDTHS.contains(w))
                    .unwrap_or(v.tab_width)
            }
            "insert_spaces" => v.insert_spaces = value.parse().unwrap_or(v.insert_spaces),
            "check_updates" => v.check_updates = value.parse().unwrap_or(v.check_updates),
            "word_wrap" => v.word_wrap = value.parse().unwrap_or(v.word_wrap),
            "show_whitespace" => v.show_whitespace = value.parse().unwrap_or(v.show_whitespace),
            "recent_files" => {
                v.recent_files = value
                    .parse()
                    .ok()
                    .filter(|n| *n <= crate::recent::MAX)
                    .unwrap_or(v.recent_files)
            }
            _ => {}
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_file_round_trip_and_bad_values() {
        let saved = "theme=dark\nfont_size=18\ntab_width=8\ninsert_spaces=false\n\
                     check_updates=false\nrecent_files=0\nword_wrap=true\nshow_whitespace=true\n";
        assert_eq!(
            parse(saved),
            Values {
                theme: ThemeChoice::Dark,
                font_size: 18.0,
                tab_width: 8,
                insert_spaces: false,
                check_updates: false,
                recent_files: 0,
                word_wrap: true,
                show_whitespace: true,
            }
        );
        let defaults = parse("");
        assert!(defaults.check_updates, "on unless turned off");
        assert_eq!(defaults.recent_files, 20);
        assert_eq!(
            parse(
                "font_size=1000\ntab_width=3\ninsert_spaces=maybe\ncheck_updates=1\n\
                 recent_files=51\ntheme=x\nnew=1\nword_wrap=yes\nshow_whitespace=on\n"
            ),
            defaults,
            "values the app doesn't offer fall back to defaults"
        );
    }
}
