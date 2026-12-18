//! The tabs open when mi-noter quit, to open them again at the next start. Kept in
//! `$XDG_STATE_HOME/mi-noter/session`, one tab per line in order, the active one marked with a
//! leading `*`: a file is its path (absolute, so it never starts with `*` or `+`); a tab with
//! unsaved text is `+` line ending, encoding, the backup holding the text and the file's path
//! (empty for an untitled tab), tab-separated. The backups are in `backup/` next to it.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use ropey::Rope;

use crate::doc::{Encoding, LineEnding};
use crate::recent::state_path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// In tab order.
    pub tabs: Vec<SessionTab>,
    /// Index into `tabs`.
    pub active: Option<usize>,
}

/// A file, unsaved text, or both (a file with unsaved changes).
#[derive(Clone, Debug, PartialEq)]
pub struct SessionTab {
    pub path: Option<PathBuf>,
    pub backup: Option<Backup>,
}

/// Unsaved text kept for the next start.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    /// UTF-8 with '\n' line breaks, as the editor holds it.
    pub file: PathBuf,
    pub eol: LineEnding,
    pub encoding: Encoding,
}

/// Where the session file and the backups go.
#[derive(Clone, Debug)]
pub struct KeepPaths {
    pub session: PathBuf,
    pub backups: PathBuf,
}

/// In `$XDG_STATE_HOME/mi-noter`.
pub fn keep_paths() -> Option<KeepPaths> {
    Some(KeepPaths {
        session: state_path("session")?,
        backups: state_path("backup")?,
    })
}

/// What to write: the backups of the tabs that changed since their last one, and the session.
pub struct Snapshot {
    pub paths: KeepPaths,
    pub writes: Vec<(PathBuf, Rope)>,
    pub session: Session,
}

/// Writes snapshots one after another on a thread of its own, so a later one always lands
/// last, and the UI never waits for the disk (except at quit, for the last one).
pub struct Keeper {
    tx: Sender<(Snapshot, Sender<io::Result<()>>)>,
}

impl Keeper {
    /// Ends when the app (the sender) is gone.
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel::<(Snapshot, Sender<io::Result<()>>)>();
        std::thread::spawn(move || {
            for (snapshot, reply) in rx {
                let _ = reply.send(write_snapshot(&snapshot));
                ctx.request_repaint();
            }
        });
        Self { tx }
    }

    /// The answer comes once this and the snapshots before it are written.
    pub fn send(&self, snapshot: Snapshot) -> Receiver<io::Result<()>> {
        let (reply, answer) = channel();
        // The thread only ends with the app.
        let _ = self.tx.send((snapshot, reply));
        answer
    }
}

/// The backups first, then the session file that names them, then the backups no longer
/// named are deleted: whenever it stops, the session file names backups that exist.
pub fn write_snapshot(snapshot: &Snapshot) -> io::Result<()> {
    let paths = &snapshot.paths;
    for (file, rope) in &snapshot.writes {
        std::fs::create_dir_all(&paths.backups)?;
        let mut bytes = Vec::with_capacity(rope.len_bytes());
        rope.chunks()
            .for_each(|c| bytes.extend_from_slice(c.as_bytes()));
        mi_kit::fs::write_atomic(file, &bytes)?;
    }
    if let Some(dir) = paths.session.parent() {
        std::fs::create_dir_all(dir)?;
    }
    mi_kit::fs::write_atomic(&paths.session, &format(&snapshot.session))?;
    remove_stale_backups(&paths.backups, &snapshot.session);
    Ok(())
}

/// Deletes the backups in `dir` that `session` doesn't use. Best effort.
fn remove_stale_backups(dir: &Path, session: &Session) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let used: Vec<&PathBuf> = session
        .tabs
        .iter()
        .filter_map(|t| Some(&t.backup.as_ref()?.file))
        .collect();
    for entry in entries.flatten() {
        if !used.contains(&&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The last session; empty when there's none.
pub fn load() -> Session {
    state_path("session")
        .and_then(|f| std::fs::read(f).ok())
        .map(|bytes| parse(&bytes))
        .unwrap_or_default()
}

fn parse(bytes: &[u8]) -> Session {
    let path = |b: &[u8]| Some(PathBuf::from(OsStr::from_bytes(b))).filter(|p| p.is_absolute());
    let mut session = Session::default();
    for line in bytes.split(|&b| b == b'\n') {
        let (active, line) = match line.strip_prefix(b"*") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let tab = match line.strip_prefix(b"+") {
            None => SessionTab {
                path: path(line),
                backup: None,
            },
            Some(rest) => {
                let mut parts = rest.splitn(4, |&b| b == b'\t');
                let (Some(eol), Some(encoding), Some(file), Some(file_path)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let eol = match eol {
                    b"LF" => LineEnding::Lf,
                    b"CRLF" => LineEnding::Crlf,
                    _ => continue,
                };
                let Some(encoding) = Encoding::ALL
                    .into_iter()
                    .find(|e| e.label().as_bytes() == encoding)
                else {
                    continue;
                };
                let Some(file) = path(file) else { continue };
                let file_path = match file_path {
                    b"" => None,
                    p => match path(p) {
                        Some(p) => Some(p),
                        None => continue,
                    },
                };
                SessionTab {
                    path: file_path,
                    backup: Some(Backup {
                        file,
                        eol,
                        encoding,
                    }),
                }
            }
        };
        let duplicate = tab.path.is_some() && session.tabs.iter().any(|t| t.path == tab.path);
        if (tab.path.is_none() && tab.backup.is_none()) || duplicate {
            continue;
        }
        if active {
            session.active = Some(session.tabs.len());
        }
        session.tabs.push(tab);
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
    for (i, tab) in session.tabs.iter().enumerate() {
        let path = tab
            .path
            .as_ref()
            .map_or(&b""[..], |p| p.as_os_str().as_bytes());
        let file = tab
            .backup
            .as_ref()
            .map_or(&b""[..], |b| b.file.as_os_str().as_bytes());
        if path.contains(&b'\n') || file.contains(&b'\n') || file.contains(&b'\t') {
            continue;
        }
        if session.active == Some(i) {
            out.push(b'*');
        }
        if let Some(backup) = &tab.backup {
            out.push(b'+');
            for part in [backup.eol.label(), backup.encoding.label()] {
                out.extend_from_slice(part.as_bytes());
                out.push(b'\t');
            }
            out.extend_from_slice(file);
            out.push(b'\t');
        }
        out.extend_from_slice(path);
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(p: &str) -> SessionTab {
        SessionTab {
            path: Some(PathBuf::from(p)),
            backup: None,
        }
    }

    #[test]
    fn round_trip_keeps_order_the_active_tab_odd_names_and_backups() {
        let odd = PathBuf::from(OsStr::from_bytes(b"/caf\xE9 x.txt"));
        let backup = |f: &str, eol, encoding| Backup {
            file: PathBuf::from(f),
            eol,
            encoding,
        };
        let session = Session {
            tabs: vec![
                file("/b"),
                SessionTab {
                    path: Some(odd),
                    backup: Some(backup("/s/backup/1", LineEnding::Crlf, Encoding::Utf16Le)),
                },
                SessionTab {
                    path: None,
                    backup: Some(backup("/s/backup/2", LineEnding::Lf, Encoding::Utf8)),
                },
                file("/a"),
            ],
            active: Some(2),
        };
        assert_eq!(
            parse(&format(&session)),
            session,
            "an untitled tab can be active"
        );
        assert_eq!(
            parse(
                b"relative\n\n/x\n/x\n*/y\n+LF\tUTF-8\t/s/3\n+XX\tUTF-8\t/s/4\t\n+LF\tUTF-8\t\t\n"
            ),
            Session {
                tabs: vec![file("/x"), file("/y")],
                active: Some(1),
            },
            "relative paths, blank lines, duplicates and broken backup lines are skipped"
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
