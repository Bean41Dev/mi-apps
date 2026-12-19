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

/// `$XDG_STATE_HOME/mi-noter/<name>`.
fn state_path(name: &str) -> Option<PathBuf> {
    mi_kit::config::state_path("mi-noter", name)
}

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
}
