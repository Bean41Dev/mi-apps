//! Light / Dark / System theme, with "System" following the desktop live through the XDG portal.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use zbus::zvariant::OwnedValue;

/// Gives widgets (text fields, buttons, selectable tabs) the small corners egui had before
/// 0.38, whose default of 6 points makes text fields look like pills; menus and windows
/// (modals) get a little more than widgets, but not egui's 6 either. For both light and dark.
pub fn small_corners(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.visuals.menu_corner_radius = egui::CornerRadius::same(3);
        style.visuals.window_corner_radius = egui::CornerRadius::same(3);
        let w = &mut style.visuals.widgets;
        for visuals in [
            &mut w.noninteractive,
            &mut w.inactive,
            &mut w.hovered,
            &mut w.active,
            &mut w.open,
        ] {
            visuals.corner_radius = egui::CornerRadius::same(2);
        }
    });
}

/// Scroll bars that keep their size and place instead of egui's floating ones, which stay
/// thin until hovered. As wide as a hovered floating bar.
pub fn solid_scroll_bars(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.spacing.scroll = egui::style::ScrollStyle {
            bar_width: 10.0,
            ..egui::style::ScrollStyle::solid()
        };
    });
}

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

    /// The name saved in settings files.
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }
}

/// The chosen theme plus the desktop's last reported one; shared (Arc) with the portal watcher thread.
pub struct Theme {
    choice: AtomicU8,
    /// The theme the desktop last asked for; applied whenever the choice is System.
    system: Mutex<Option<egui::Theme>>,
}

impl Theme {
    pub fn new(choice: ThemeChoice) -> Self {
        Self {
            choice: AtomicU8::new(choice as u8),
            system: Mutex::new(None),
        }
    }

    pub fn choice(&self) -> ThemeChoice {
        ThemeChoice::ALL[self.choice.load(Ordering::Relaxed) as usize]
    }

    /// Stores and applies the choice; saving is the app's job.
    pub fn set_choice(&self, ctx: &egui::Context, choice: ThemeChoice) {
        self.choice.store(choice as u8, Ordering::Relaxed);
        self.apply(ctx);
    }

    pub fn apply(&self, ctx: &egui::Context) {
        match self.choice() {
            ThemeChoice::Light => ctx.set_theme(egui::Theme::Light),
            ThemeChoice::Dark => ctx.set_theme(egui::Theme::Dark),
            // Desktop didn't say (no portal): let egui pick its default.
            ThemeChoice::System => match *self.system.lock().unwrap() {
                Some(theme) => ctx.set_theme(theme),
                None => ctx.set_theme(egui::ThemePreference::System),
            },
        }
    }

    /// Called by the watcher; only takes effect (and repaints) while the choice is System.
    pub fn system_changed(&self, ctx: &egui::Context, theme: Option<egui::Theme>) {
        *self.system.lock().unwrap() = theme;
        if self.choice() == ThemeChoice::System {
            self.apply(ctx);
            ctx.request_repaint();
        }
    }
}

const APPEARANCE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME: &str = "color-scheme";

/// winit reports no system theme on Linux, so read it from the XDG desktop portal before
/// returning and keep following its SettingChanged signal on a background thread. No portal or
/// no D-Bus: returns quietly. A portal that doesn't answer within a moment (GNOME's sometimes
/// hangs, or takes its 25 s start-up timeout) is asked again on the thread, so the window
/// doesn't freeze waiting for it.
pub fn follow_system(ctx: &egui::Context, theme: Arc<Theme>) {
    let conn = zbus::blocking::connection::Builder::session()
        .map(|b| b.method_timeout(std::time::Duration::from_millis(300)))
        .and_then(|b| b.build());
    let Ok(conn) = conn else {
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
    let read = |portal: &zbus::blocking::Proxy| {
        portal.call::<_, _, OwnedValue>("ReadOne", &(APPEARANCE, COLOR_SCHEME))
    };
    let timed_out = match read(&portal) {
        Err(zbus::Error::InputOutput(e)) if e.kind() == std::io::ErrorKind::TimedOut => true,
        initial => {
            theme.system_changed(ctx, initial.ok().and_then(theme_from));
            false
        }
    };
    let Ok(changes) = changes else { return };
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        if timed_out {
            // Again without the time limit, on a connection of its own.
            let slow = zbus::blocking::Connection::session().and_then(|conn| {
                let portal = zbus::blocking::Proxy::new(
                    &conn,
                    "org.freedesktop.portal.Desktop",
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                )?;
                read(&portal)
            });
            theme.system_changed(&ctx, slow.ok().and_then(theme_from));
        }
        for msg in changes {
            let Ok((namespace, key, value)) =
                msg.body().deserialize::<(String, String, OwnedValue)>()
            else {
                continue;
            };
            if namespace == APPEARANCE && key == COLOR_SCHEME {
                theme.system_changed(&ctx, theme_from(value));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_corners_survive_switching_between_light_and_dark() {
        let ctx = egui::Context::default();
        small_corners(&ctx);
        for theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            ctx.set_theme(theme);
            let visuals = &ctx.global_style().visuals;
            let widgets = &visuals.widgets;
            assert_eq!(
                widgets.inactive.corner_radius,
                egui::CornerRadius::same(2),
                "{theme:?}"
            );
            assert_eq!(visuals.menu_corner_radius, egui::CornerRadius::same(3));
            assert_eq!(visuals.window_corner_radius, egui::CornerRadius::same(3));
            assert_eq!(
                widgets.hovered.corner_radius,
                egui::CornerRadius::same(2),
                "{theme:?}"
            );
        }
    }

    #[test]
    fn fixed_theme_ignores_the_desktop_until_system_is_chosen() {
        let ctx = egui::Context::default();
        let theme = Theme::new(ThemeChoice::Light);
        theme.apply(&ctx);
        theme.system_changed(&ctx, Some(egui::Theme::Dark));
        assert_eq!(
            ctx.theme(),
            egui::Theme::Light,
            "desktop change ignored while Light is chosen"
        );

        theme.set_choice(&ctx, ThemeChoice::System);
        assert_eq!(
            ctx.theme(),
            egui::Theme::Dark,
            "System picks up the remembered desktop theme"
        );
        theme.system_changed(&ctx, Some(egui::Theme::Light));
        assert_eq!(ctx.theme(), egui::Theme::Light, "and follows it live");
    }
}
