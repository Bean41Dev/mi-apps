//! The files open when mi-noter quit, to open them again at the next start. Kept in
//! `$XDG_STATE_HOME/mi-noter/session`: one path per line in tab order, the active one marked
//! with a leading `*` (paths are absolute, so they never start with one).

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::recent::state_path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// In tab order.
    pub paths: Vec<PathBuf>,
    pub active: Option<PathBuf>,
}

/// The last session; empty when there's none.
pub fn load() -> Session {
    state_path("session")
        .and_then(|f| std::fs::read(f).ok())
        .map(|bytes| parse(&bytes))
        .unwrap_or_default()
}

/// Called on exit, so it writes right away (not in the background). Best effort.
pub fn save(session: &Session) {
    let Some(file) = state_path("session") else {
        return;
    };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = mi_kit::fs::write_atomic(&file, &format(session));
}

fn parse(bytes: &[u8]) -> Session {
    let mut session = Session::default();
    for line in bytes.split(|&b| b == b'\n') {
        let (active, line) = match line.strip_prefix(b"*") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let path = PathBuf::from(OsStr::from_bytes(line));
        if !path.is_absolute() || session.paths.contains(&path) {
            continue;
        }
        if active {
            session.active = Some(path.clone());
        }
        session.paths.push(path);
    }
    session
}

/// The window as it was at quit, kept in `$XDG_STATE_HOME/mi-noter/window`.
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
    pub fn update(&mut self, input: &eframe::egui::InputState) {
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
}

pub fn load_window() -> Window {
    state_path("window")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|text| parse_window(&text))
        .unwrap_or_default()
}

/// Called on exit, so it writes right away. Best effort.
pub fn save_window(window: &Window) {
    let Some(file) = state_path("window") else {
        return;
    };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = mi_kit::fs::write_atomic(&file, format_window(window).as_bytes());
}

fn parse_window(text: &str) -> Window {
    let mut values = std::collections::HashMap::new();
    for (key, value) in mi_kit::config::entries(text) {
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

fn format_window(window: &Window) -> String {
    let mut out = String::new();
    if let Some([w, h]) = window.size {
        out += &format!("width={w}\nheight={h}\n");
    }
    if let Some([x, y]) = window.pos {
        out += &format!("x={x}\ny={y}\n");
    }
    out + &format!("maximized={}\n", window.maximized)
}

/// A path with a line break in its name can't be stored and is left out.
fn format(session: &Session) -> Vec<u8> {
    let mut out = Vec::new();
    for path in &session.paths {
        let bytes = path.as_os_str().as_bytes();
        if bytes.contains(&b'\n') {
            continue;
        }
        if session.active.as_ref() == Some(path) {
            out.push(b'*');
        }
        out.extend_from_slice(bytes);
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_order_the_active_tab_and_odd_names() {
        let odd = PathBuf::from(OsStr::from_bytes(b"/caf\xE9.txt"));
        let session = Session {
            paths: vec![PathBuf::from("/b"), odd.clone(), PathBuf::from("/a")],
            active: Some(odd),
        };
        assert_eq!(parse(&format(&session)), session);
        assert_eq!(
            parse(b"relative\n\n/x\n/x\n*/y\n"),
            Session {
                paths: vec![PathBuf::from("/x"), PathBuf::from("/y")],
                active: Some(PathBuf::from("/y")),
            },
            "relative paths, blank lines and duplicates are skipped"
        );
    }

    #[test]
    fn window_keeps_its_size_from_before_maximizing() {
        use eframe::egui;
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

        assert_eq!(parse_window(&format_window(&window)), window);
        let wayland = Window {
            size: Some([1000.5, 680.0]),
            ..Default::default()
        };
        assert_eq!(
            parse_window(&format_window(&wayland)),
            wayland,
            "no position"
        );
        assert_eq!(
            parse_window("width=0\nheight=5\nx=nan\ny=2\nmaximized=yes\n"),
            Window::default(),
            "bad values are left out"
        );
    }
}
