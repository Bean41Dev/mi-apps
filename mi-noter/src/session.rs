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
}
