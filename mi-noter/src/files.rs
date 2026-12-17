//! File I/O, all off the UI thread: loading, saving, and the portal file dialogs. Results come
//! back through a channel that the app drains every frame.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use eframe::egui;
use ropey::Rope;

use crate::doc::{LineEnding, Loaded};
use crate::portal;

/// What a file dialog was opened for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Open,
    /// Save the tab with this id under the chosen name.
    SaveAs(u64),
    /// The folder for Find in Files.
    Folder,
}

pub enum Done {
    Loaded {
        path: PathBuf,
        result: io::Result<Loaded>,
    },
    Saved {
        tab: u64,
        path: PathBuf,
        /// `Doc::state` when the save started.
        state: Option<u64>,
        result: io::Result<()>,
    },
    Picked {
        pick: Pick,
        /// Err: no portal, so ask for a path in the app instead.
        result: zbus::Result<Option<Vec<PathBuf>>>,
    },
}

pub struct Jobs {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    ctx: egui::Context,
}

impl Jobs {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, ctx }
    }

    fn spawn(&self, job: impl FnOnce() -> Done + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            // The receiver only goes away when the app is closing.
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    pub fn finished(&self) -> impl Iterator<Item = Done> + '_ {
        self.rx.try_iter()
    }

    pub fn load(&self, path: PathBuf) {
        self.spawn(move || Done::Loaded {
            result: std::fs::read(&path).map(|bytes| decode(path.clone(), bytes)),
            path,
        });
    }

    /// `rope` is a snapshot (cloning a rope is cheap), so editing can go on while it saves.
    pub fn save(
        &self,
        tab: u64,
        path: PathBuf,
        rope: Rope,
        eol: LineEnding,
        bom: bool,
        state: Option<u64>,
    ) {
        self.spawn(move || Done::Saved {
            result: mi_kit::fs::write_atomic(&path, &encode(&rope, eol, bom)),
            tab,
            path,
            state,
        });
    }

    pub fn pick(&self, pick: Pick, folder: Option<PathBuf>, name: String) {
        self.spawn(move || {
            let folder = folder.as_deref();
            let result = match pick {
                Pick::Open => portal::open_files("Open", folder),
                Pick::SaveAs(_) => {
                    portal::save_file("Save As", folder, &name).map(|path| path.map(|p| vec![p]))
                }
                Pick::Folder => portal::pick_folder("Find in Files: Folder", folder)
                    .map(|path| path.map(|p| vec![p])),
            };
            Done::Picked { pick, result }
        });
    }
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Decodes a file: strips a UTF-8 BOM, converts CRLF to '\n' and remembers which ending the
/// file used. A file that isn't valid UTF-8 is shown with replacement characters and opened
/// read-only, so it's never silently changed.
pub fn decode(path: PathBuf, mut bytes: Vec<u8>) -> Loaded {
    let bom = bytes.starts_with(BOM);
    if bom {
        bytes.drain(..BOM.len());
    }
    let (text, read_only) = match String::from_utf8(bytes) {
        Ok(text) => (text, None),
        Err(e) => (
            String::from_utf8_lossy(e.as_bytes()).into_owned(),
            Some("Not valid UTF-8: opened read-only so it isn't changed.".to_owned()),
        ),
    };
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    let (text, eol) = if crlf > 0 && crlf >= lf {
        (text.replace("\r\n", "\n"), LineEnding::Crlf)
    } else if crlf > 0 {
        (text.replace("\r\n", "\n"), LineEnding::Lf)
    } else {
        (text, LineEnding::Lf)
    };
    let max_cols = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    Loaded {
        path,
        text,
        eol,
        mixed_eol: crlf > 0 && lf > 0,
        bom,
        read_only,
        max_cols,
    }
}

pub fn encode(rope: &Rope, eol: LineEnding, bom: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(rope.len_bytes() + rope.len_lines() + BOM.len());
    if bom {
        out.extend_from_slice(BOM);
    }
    for chunk in rope.chunks() {
        match eol {
            LineEnding::Lf => out.extend_from_slice(chunk.as_bytes()),
            LineEnding::Crlf => {
                for (i, part) in chunk.split('\n').enumerate() {
                    if i > 0 {
                        out.extend_from_slice(b"\r\n");
                    }
                    out.extend_from_slice(part.as_bytes());
                }
            }
        }
    }
    out
}

/// The folder to start a file dialog in: next to the current file, else the home folder.
pub fn dialog_folder(path: Option<&Path>) -> Option<PathBuf> {
    path.and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(bytes: &[u8]) -> (Loaded, Vec<u8>) {
        let loaded = decode(PathBuf::from("/x"), bytes.to_vec());
        let saved = encode(&Rope::from_str(&loaded.text), loaded.eol, loaded.bom);
        (loaded, saved)
    }

    #[test]
    fn line_endings_and_bom_survive_a_round_trip() {
        for bytes in [
            &b"a\nb\n"[..],
            b"a\r\nb\r\n",
            b"\xEF\xBB\xBFa\r\nb",
            b"lone\rcr\n",
            b"\r\r\n",
            b"",
        ] {
            let (_, saved) = round_trip(bytes);
            assert_eq!(saved, bytes, "{bytes:?}");
        }
        let (loaded, _) = round_trip(b"\xEF\xBB\xBFa\r\nb");
        assert_eq!((loaded.eol, loaded.bom), (LineEnding::Crlf, true));
    }

    #[test]
    fn mixed_endings_save_as_the_majority() {
        let (loaded, saved) = round_trip(b"a\r\nb\r\nc\n");
        assert!(loaded.mixed_eol);
        assert_eq!(saved, b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn invalid_utf8_opens_read_only() {
        let loaded = decode(PathBuf::from("/x"), b"caf\xE9\n".to_vec());
        assert!(loaded.read_only.is_some());
        assert_eq!(loaded.text, "caf\u{FFFD}\n");
        assert!(
            decode(PathBuf::from("/x"), "café".into())
                .read_only
                .is_none()
        );
    }

    #[test]
    fn crlf_split_across_rope_chunks_is_encoded_once() {
        // Long enough for ropey to split it into several chunks.
        let text = "line\n".repeat(10_000);
        let saved = encode(&Rope::from_str(&text), LineEnding::Crlf, false);
        assert_eq!(saved, "line\r\n".repeat(10_000).as_bytes());
    }
}
