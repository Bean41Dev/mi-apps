//! The last files opened or saved, for File > Open Recent. Kept in
//! `$XDG_STATE_HOME/<app>/recent` (normally `~/.local/state`), where XDG puts history, one
//! path per line.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::{fs, thread};

use crate::config::state_path;

/// The most the list can be set to keep (Settings > Recent files).
pub const MAX: usize = 50;

#[derive(Default)]
pub struct Recent {
    paths: Vec<PathBuf>,
    /// How many to keep; 0 keeps none.
    limit: usize,
    /// None: not saved anywhere (tests).
    file: Option<PathBuf>,
    /// Counts changes, so a slow background save never overwrites a newer list.
    generation: u64,
}

impl Recent {
    /// `app`'s list, keeping at most `limit`.
    pub fn load(app: &str, limit: usize) -> Self {
        let file = state_path(app, "recent");
        let mut paths = file
            .as_deref()
            .and_then(|f| fs::read(f).ok())
            .map(|bytes| parse(&bytes))
            .unwrap_or_default();
        paths.truncate(limit);
        Self {
            paths,
            limit,
            file,
            generation: 0,
        }
    }

    /// Keeps at most `limit` from now on, dropping the oldest beyond it.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        if self.paths.len() > limit {
            self.paths.truncate(limit);
            self.save();
        }
    }

    /// Reads the saved list again, for apps with a window per process: what the others
    /// added since isn't lost by this one's next save.
    pub fn reload(&mut self) {
        if let Some(bytes) = self.file.as_deref().and_then(|f| fs::read(f).ok()) {
            self.paths = parse(&bytes);
            self.paths.truncate(self.limit);
        }
    }

    /// Newest first.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Puts `path` at the top.
    pub fn add(&mut self, path: &Path) {
        if self.limit == 0 || self.paths.first().is_some_and(|p| p == path) {
            return;
        }
        self.paths.retain(|p| p != path);
        self.paths.insert(0, path.to_path_buf());
        self.paths.truncate(self.limit);
        self.save();
    }

    pub fn remove(&mut self, path: &Path) {
        let before = self.paths.len();
        self.paths.retain(|p| p != path);
        if self.paths.len() != before {
            self.save();
        }
    }

    pub fn clear(&mut self) {
        self.paths.clear();
        self.save();
    }

    /// Best effort, off the UI thread: a failed save only means the list isn't remembered.
    fn save(&mut self) {
        static WRITTEN: Mutex<u64> = Mutex::new(0);
        let Some(file) = self.file.clone() else {
            return;
        };
        self.generation += 1;
        let (generation, bytes) = (self.generation, format(&self.paths));
        thread::spawn(move || {
            let mut written = WRITTEN.lock().unwrap();
            if generation <= *written {
                return;
            }
            *written = generation;
            if let Some(dir) = file.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = crate::fs::write_atomic(&file, &bytes);
        });
    }
}

/// `path` for a menu, with the home folder as `~`.
pub fn menu_path(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Paths as raw bytes, so names that aren't UTF-8 survive. Only absolute paths, newest first.
fn parse(bytes: &[u8]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        let path = Path::new(OsStr::from_bytes(line));
        if path.is_absolute() && !paths.iter().any(|p| p == path) && paths.len() < MAX {
            paths.push(path.to_path_buf());
        }
    }
    paths
}

/// One path per line; a path with a line break in its name can't be stored and is left out.
fn format(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        let bytes = path.as_os_str().as_bytes();
        if !bytes.contains(&b'\n') {
            out.extend_from_slice(bytes);
            out.push(b'\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn newest_first_without_duplicates_and_at_most_the_limit() {
        // No file: tests never touch the real list.
        let mut recent = Recent::default();
        recent.set_limit(10);
        for i in 0..12 {
            recent.add(&p(&format!("/f{i}")));
        }
        recent.add(&p("/f5"));
        let names: Vec<_> = recent
            .paths()
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "/f5", "/f11", "/f10", "/f9", "/f8", "/f7", "/f6", "/f4", "/f3", "/f2"
            ]
        );
        recent.remove(&p("/f11"));
        assert_eq!(recent.paths()[1], p("/f10"));

        recent.set_limit(3);
        assert_eq!(
            recent.paths(),
            [p("/f5"), p("/f10"), p("/f9")],
            "a lower limit trims"
        );
        recent.clear();
        assert!(recent.paths().is_empty());
        recent.set_limit(0);
        recent.add(&p("/x"));
        assert!(recent.paths().is_empty(), "0 keeps none");
    }

    #[test]
    fn file_round_trip_keeps_odd_names_and_drops_bad_lines() {
        let odd = PathBuf::from(OsStr::from_bytes(b"/caf\xE9 name.txt"));
        let paths = vec![odd.clone(), p("/a/b"), p("/with\nbreak")];
        let bytes = format(&paths);
        assert_eq!(parse(&bytes), [odd, p("/a/b")]);
        assert_eq!(
            parse(b"relative/x\n\n/a\n/a\n/b\n"),
            [p("/a"), p("/b")],
            "relative paths, blank lines and duplicates are skipped"
        );
    }
}
