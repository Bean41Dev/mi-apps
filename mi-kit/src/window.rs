//! The window's size and place at quit, kept in `$XDG_STATE_HOME/<app>/window` and given to
//! the window at the next start.

use eframe::egui;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Window {
    /// Inner size in points; while maximized, the size from before.
    pub size: Option<[f32; 2]>,
    /// Outer top left in points. Only X11 tells it (and lets it be set): on Wayland the
    /// compositor places windows.
    pub pos: Option<[f32; 2]>,
    pub maximized: bool,
}

impl Window {
    /// Follows the window, called every frame. Maximized, minimized or full screen keep the
    /// size and position from before, so un-maximizing after a restart returns to them.
    pub fn update(&mut self, input: &egui::InputState) {
        let info = input.viewport();
        if info.minimized == Some(true) {
            return;
        }
        self.maximized = info.maximized == Some(true);
        if self.maximized || info.fullscreen == Some(true) {
            return;
        }
        let size = input.viewport_rect().size();
        self.size = Some([size.x, size.y]);
        if let Some(outer) = info.outer_rect {
            self.pos = Some([outer.min.x, outer.min.y]);
        }
    }

    /// `viewport` opened as the window was, else at `size`.
    pub fn viewport(
        &self,
        viewport: egui::ViewportBuilder,
        size: [f32; 2],
    ) -> egui::ViewportBuilder {
        let viewport = viewport
            .with_inner_size(self.size.unwrap_or(size))
            .with_maximized(self.maximized);
        // shortcut: an X11 position is used as saved, so a window last on a monitor that's gone
        // opens off screen; check it against the monitors if that turns up.
        match self.pos {
            Some(pos) => viewport.with_position(pos),
            None => viewport,
        }
    }
}

pub fn load(app: &str) -> Window {
    crate::config::state_path(app, "window")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Called on exit, so it writes right away. Best effort.
pub fn save(app: &str, window: &Window) {
    let Some(file) = crate::config::state_path(app, "window") else {
        return;
    };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = crate::fs::write_atomic(&file, format(window).as_bytes());
}

fn parse(text: &str) -> Window {
    let mut values = std::collections::HashMap::new();
    for (key, value) in crate::config::entries(text) {
        values.insert(key, value);
    }
    let num = |key| {
        values
            .get(key)?
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
    };
    let pair = |a, b| Some([num(a)?, num(b)?]);
    Window {
        size: pair("width", "height").filter(|[w, h]| *w > 0.0 && *h > 0.0),
        pos: pair("x", "y"),
        maximized: values.get("maximized") == Some(&"true"),
    }
}

fn format(window: &Window) -> String {
    let mut out = String::new();
    if let Some([w, h]) = window.size {
        out += &format!("width={w}\nheight={h}\n");
    }
    if let Some([x, y]) = window.pos {
        out += &format!("x={x}\ny={y}\n");
    }
    out + &format!("maximized={}\n", window.maximized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_keeps_its_size_from_before_maximizing() {
        let ctx = egui::Context::default();
        let mut window = Window::default();
        let frame = |window: &mut Window, w: f32, h: f32, info: egui::ViewportInfo| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                ..Default::default()
            };
            input.viewports.insert(egui::ViewportId::ROOT, info);
            let mut out = ctx.run_ui(input, |ui| ui.ctx().input(|i| window.update(i)));
            // No renderer here to take the font atlas.
            out.textures_delta.clear();
        };
        let at = |x, y| egui::ViewportInfo {
            outer_rect: Some(egui::Rect::from_min_size(
                egui::pos2(x, y),
                egui::vec2(9.0, 9.0),
            )),
            ..Default::default()
        };
        frame(&mut window, 900.0, 600.0, at(40.0, 30.0));
        frame(
            &mut window,
            1920.0,
            1050.0,
            egui::ViewportInfo {
                maximized: Some(true),
                ..at(0.0, 0.0)
            },
        );
        let expected = Window {
            size: Some([900.0, 600.0]),
            pos: Some([40.0, 30.0]),
            maximized: true,
        };
        assert_eq!(
            window, expected,
            "maximized: the size and place from before"
        );
        frame(
            &mut window,
            0.0,
            0.0,
            egui::ViewportInfo {
                minimized: Some(true),
                ..Default::default()
            },
        );
        assert_eq!(window, expected, "minimizing changes nothing");

        assert_eq!(parse(&format(&window)), window);
        let wayland = Window {
            size: Some([1000.5, 680.0]),
            ..Default::default()
        };
        assert_eq!(parse(&format(&wayland)), wayland, "no position");
        assert_eq!(
            parse("width=0\nheight=5\nx=nan\ny=2\nmaximized=yes\n"),
            Window::default(),
            "bad values are left out"
        );
    }
}
