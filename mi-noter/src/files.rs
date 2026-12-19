//! File I/O, all off the UI thread: loading, saving, and the portal file dialogs. Results come
//! back through a channel that the app drains every frame.

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use ropey::Rope;

use crate::doc::{Encoding, LineEnding, Loaded};
use mi_kit::portal;

/// What a file dialog was opened for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Open,
    /// Save the tab with this id under the chosen name.
    SaveAs(u64),
    /// The folder for Find in Files.
    Folder,
    /// Save the plot tab with this id as a PNG picture.
    Png(u64),
}

/// What a file on disk looks like, to notice when another program changes it: a new
/// modification time or size, or a new inode when a tool replaces the file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    modified: (i64, i64),
    len: u64,
    inode: (u64, u64),
}

/// None when the file isn't there (or can't be looked at).
pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some(Stamp {
        modified: (m.mtime(), m.mtime_nsec()),
        len: m.size(),
        inode: (m.dev(), m.ino()),
    })
}

/// Reads and decodes a file, with its stamp taken first: if it changes while being read,
/// the watcher still sees a newer stamp afterwards.
fn read(path: &Path) -> io::Result<Loaded> {
    let stamp = stamp(path);
    let mut loaded = decode(path.to_path_buf(), std::fs::read(path)?);
    loaded.stamp = stamp;
    Ok(loaded)
}

pub enum Done {
    Loaded {
        path: PathBuf,
        result: io::Result<Loaded>,
    },
    /// An open file read again after it changed on disk.
    Reloaded {
        tab: u64,
        result: io::Result<Loaded>,
    },
    Saved {
        tab: u64,
        path: PathBuf,
        /// `Doc::state` when the save started, and the text saved.
        state: Option<u64>,
        text: Rope,
        result: io::Result<()>,
        /// The file as saved, so the watcher doesn't take our own save for someone else's.
        stamp: Option<Stamp>,
    },
    /// Files dropped on the window.
    Open(Vec<PathBuf>),
    /// Files from a later launch, and its activation token to come to the front with.
    Launched {
        paths: Vec<PathBuf>,
        token: Option<String>,
    },
    /// A watched file changed on disk (None: it's gone).
    OnDisk { path: PathBuf, stamp: Option<Stamp> },
    /// A plot saved as a picture.
    Exported {
        path: PathBuf,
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
    /// The files the watcher checks.
    watched: Arc<Mutex<Vec<PathBuf>>>,
}

/// How often the watcher looks at the open files.
const WATCH_EVERY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1000 });

impl Jobs {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        let watched = Arc::new(Mutex::new(Vec::new()));
        let (list, out, repaint) = (Arc::clone(&watched), tx.clone(), ctx.clone());
        thread::spawn(move || watch(&list, &out, &repaint));
        Self {
            tx,
            rx,
            ctx,
            watched,
        }
    }

    /// For threads of their own that report here, e.g. dropped files.
    pub fn sender(&self) -> Sender<Done> {
        self.tx.clone()
    }

    /// The files to watch for changes by other programs.
    pub fn watch(&self, paths: Vec<PathBuf>) {
        let mut watched = self.watched.lock().unwrap();
        if *watched != paths {
            *watched = paths;
        }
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
            result: read(&path),
            path,
        });
    }

    pub fn reload(&self, tab: u64, path: PathBuf) {
        self.spawn(move || Done::Reloaded {
            tab,
            result: read(&path),
        });
    }

    /// `rope` is a snapshot (cloning a rope is cheap), so editing can go on while it saves.
    pub fn save(
        &self,
        tab: u64,
        path: PathBuf,
        rope: Rope,
        eol: LineEnding,
        encoding: Encoding,
        state: Option<u64>,
    ) {
        self.spawn(move || {
            // A char the encoding has no bytes for stops the save: the file stays as it was.
            let result = match encode(&rope, eol, encoding) {
                Ok(bytes) => mi_kit::fs::write_atomic(&path, &bytes),
                Err(c) => Err(io::Error::other(format!(
                    "“{c}” can't be written in {}. Click the encoding in the status bar to \
                     choose UTF-8.",
                    encoding.label()
                ))),
            };
            Done::Saved {
                stamp: stamp(&path),
                result,
                tab,
                path,
                state,
                text: rope,
            }
        });
    }

    pub fn pick(&self, pick: Pick, folder: Option<PathBuf>, name: String) {
        self.spawn(move || {
            let folder = folder.as_deref();
            let result = match pick {
                Pick::Open => portal::open_files("Open", folder, &[]),
                Pick::SaveAs(_) => {
                    portal::save_file("Save As", folder, &name).map(|path| path.map(|p| vec![p]))
                }
                Pick::Folder => portal::pick_folder("Find in Files: Folder", folder)
                    .map(|path| path.map(|p| vec![p])),
                Pick::Png(_) => portal::save_file("Save Plot as PNG", folder, &name)
                    .map(|path| path.map(|p| vec![p])),
            };
            Done::Picked { pick, result }
        });
    }

    /// Saves the part `rect` (in points) of the next frame drawn as a PNG picture.
    pub fn save_png(&self, path: PathBuf, rect: egui::Rect) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let ppp = self.ctx.pixels_per_point();
        let callback = egui::ScreenshotCallback::new(move |image: Arc<egui::ColorImage>| {
            thread::spawn(move || {
                let (w, h) = (image.width(), image.height());
                let whole = egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w as f32, h as f32) / ppp,
                );
                let image = image.region(&rect.intersect(whole), Some(ppp));
                let result =
                    png_bytes(&image).and_then(|bytes| mi_kit::fs::write_atomic(&path, &bytes));
                let _ = tx.send(Done::Exported { path, result });
                ctx.request_repaint();
            });
        });
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Screenshot(callback));
    }
}

fn png_bytes(image: &egui::ColorImage) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let (w, h) = (image.width(), image.height());
    let mut encoder = png::Encoder::new(&mut out, w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(io::Error::other)?;
    writer
        .write_image_data(image.as_raw())
        .map_err(io::Error::other)?;
    writer.finish().map_err(io::Error::other)?;
    Ok(out)
}

/// Looks at the watched files every `WATCH_EVERY` and reports the ones that look different
/// from the last look (and each new one once). Ends when the app is gone.
fn watch(list: &Arc<Mutex<Vec<PathBuf>>>, out: &Sender<Done>, ctx: &egui::Context) {
    let mut seen: HashMap<PathBuf, Option<Stamp>> = HashMap::new();
    // The app holds the other reference.
    while Arc::strong_count(list) > 1 {
        thread::sleep(WATCH_EVERY);
        let paths = list.lock().unwrap().clone();
        seen.retain(|p, _| paths.contains(p));
        for path in paths {
            let now = stamp(&path);
            if seen.get(&path) != Some(&now) {
                seen.insert(path.clone(), now);
                if out.send(Done::OnDisk { path, stamp: now }).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        }
    }
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

const UTF16_LE_BOM: &[u8] = b"\xFF\xFE";
const UTF16_BE_BOM: &[u8] = b"\xFE\xFF";

/// Windows-1252's chars for the bytes 0x80–0x9F (0xA0–0xFF are Latin-1's, the same as their
/// code points). The five it leaves undefined keep the control char of their number, as
/// browsers do, so every byte reads and writes back the same.
const CP1252: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

/// The file's text and how it's stored: a byte order mark decides, else valid UTF-8 is
/// UTF-8, a file with NUL bytes is binary (shown read-only), and the rest is Windows-1252,
/// which has a char for every byte.
// shortcut: UTF-16 without a byte order mark opens as binary, and other single-byte
// encodings (Cyrillic, Greek…) as Windows-1252; detect them if files like that turn up.
fn decode_text(bytes: Vec<u8>) -> (String, Encoding, Option<String>) {
    let read_only = |why: &str| Some(format!("{why}: opened read-only so it isn't changed."));
    let utf16 = |bytes: &[u8], from: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&b| from(b)).collect();
        match String::from_utf16(&units) {
            Ok(text) if bytes.len().is_multiple_of(2) => (text, None),
            _ => (
                String::from_utf16_lossy(&units),
                read_only("Not valid UTF-16"),
            ),
        }
    };
    if let Some(rest) = bytes.strip_prefix(UTF16_LE_BOM) {
        let (text, ro) = utf16(rest, u16::from_le_bytes);
        return (text, Encoding::Utf16Le, ro);
    }
    if let Some(rest) = bytes.strip_prefix(UTF16_BE_BOM) {
        let (text, ro) = utf16(rest, u16::from_be_bytes);
        return (text, Encoding::Utf16Be, ro);
    }
    if let Some(rest) = bytes.strip_prefix(BOM) {
        return match std::str::from_utf8(rest) {
            Ok(text) => (text.to_owned(), Encoding::Utf8Bom, None),
            Err(_) => (
                String::from_utf8_lossy(rest).into_owned(),
                Encoding::Utf8Bom,
                read_only("Not valid UTF-8"),
            ),
        };
    }
    match String::from_utf8(bytes) {
        Ok(text) => (text, Encoding::Utf8, None),
        Err(e) if e.as_bytes().contains(&0) => (
            String::from_utf8_lossy(e.as_bytes()).into_owned(),
            Encoding::Utf8,
            read_only("A binary file"),
        ),
        Err(e) => {
            let text = (e.as_bytes().iter())
                .map(|&b| match b {
                    0x80..=0x9F => CP1252[usize::from(b - 0x80)],
                    _ => char::from(b),
                })
                .collect();
            (text, Encoding::Windows1252, None)
        }
    }
}

/// Decodes a file (see `decode_text`), converts CRLF to '\n' and remembers which ending the
/// file used. A file it can't decode is shown with replacement characters and opened
/// read-only, so it's never silently changed.
pub fn decode(path: PathBuf, bytes: Vec<u8>) -> Loaded {
    let (text, encoding, read_only) = decode_text(bytes);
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
        encoding,
        read_only,
        max_cols,
        stamp: None,
    }
}

/// The file's bytes; the first char that `encoding` has no bytes for if there is one.
pub fn encode(rope: &Rope, eol: LineEnding, encoding: Encoding) -> Result<Vec<u8>, char> {
    let mut out = Vec::with_capacity(rope.len_bytes() + rope.len_lines() + BOM.len());
    let push = |out: &mut Vec<u8>, s: &str| -> Result<(), char> {
        match encoding {
            Encoding::Utf8 | Encoding::Utf8Bom => out.extend_from_slice(s.as_bytes()),
            Encoding::Utf16Le => s.encode_utf16().for_each(|u| out.extend(u.to_le_bytes())),
            Encoding::Utf16Be => s.encode_utf16().for_each(|u| out.extend(u.to_be_bytes())),
            Encoding::Windows1252 => {
                for c in s.chars() {
                    let byte = match u32::from(c) {
                        n @ (0..0x80 | 0xA0..=0xFF) => n as u8,
                        _ => match CP1252.iter().position(|&w| w == c) {
                            Some(i) => 0x80 + i as u8,
                            None => return Err(c),
                        },
                    };
                    out.push(byte);
                }
            }
        }
        Ok(())
    };
    out.extend_from_slice(match encoding {
        Encoding::Utf8Bom => BOM,
        Encoding::Utf16Le => UTF16_LE_BOM,
        Encoding::Utf16Be => UTF16_BE_BOM,
        Encoding::Utf8 | Encoding::Windows1252 => b"",
    });
    for chunk in rope.chunks() {
        match eol {
            LineEnding::Lf => push(&mut out, chunk)?,
            LineEnding::Crlf => {
                for (i, part) in chunk.split('\n').enumerate() {
                    if i > 0 {
                        push(&mut out, "\r\n")?;
                    }
                    push(&mut out, part)?;
                }
            }
        }
    }
    Ok(out)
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
        let rope = Rope::from_str(&loaded.text);
        let saved = encode(&rope, loaded.eol, loaded.encoding).unwrap();
        (loaded, saved)
    }

    #[test]
    fn line_endings_and_encodings_survive_a_round_trip() {
        let all_bytes: Vec<u8> = (1..=255).filter(|&b| b != b'\r').collect();
        for (bytes, encoding) in [
            (&b"a\nb\n"[..], Encoding::Utf8),
            (b"a\r\nb\r\n", Encoding::Utf8),
            (b"\xEF\xBB\xBFa\r\nb", Encoding::Utf8Bom),
            (b"lone\rcr\n", Encoding::Utf8),
            (b"\r\r\n", Encoding::Utf8),
            (b"", Encoding::Utf8),
            (b"\xFF\xFEc\0a\0f\0\xE9\0\r\0\n\0", Encoding::Utf16Le),
            (
                b"\xFE\xFF\0c\0a\0f\0\xE9\xD8\x3D\xDE\x00",
                Encoding::Utf16Be,
            ),
            (b"caf\xE9 \x80 \x81 \x9F\n", Encoding::Windows1252),
            (&all_bytes, Encoding::Windows1252),
        ] {
            let (loaded, saved) = round_trip(bytes);
            assert_eq!(loaded.encoding, encoding, "{bytes:?}");
            assert_eq!(loaded.read_only, None, "{bytes:?}");
            assert_eq!(saved, bytes, "{bytes:?}");
        }
        let (loaded, _) = round_trip(b"\xEF\xBB\xBFa\r\nb");
        assert_eq!(loaded.eol, LineEnding::Crlf);
        let (loaded, _) = round_trip(b"\xFE\xFF\0c\0a\0f\0\xE9\xD8\x3D\xDE\x00");
        assert_eq!(loaded.text, "café😀");
        let (loaded, _) = round_trip(b"caf\xE9 \x80\n");
        assert_eq!(loaded.text, "café €\n");
    }

    #[test]
    fn saving_converts_and_stops_at_a_char_the_encoding_lacks() {
        let rope = Rope::from_str("é€\n");
        let le = encode(&rope, LineEnding::Crlf, Encoding::Utf16Le).unwrap();
        assert_eq!(le, b"\xFF\xFE\xE9\0\xAC\x20\r\0\n\0");
        let ansi = encode(&rope, LineEnding::Lf, Encoding::Windows1252).unwrap();
        assert_eq!(ansi, b"\xE9\x80\n");
        let arrow = Rope::from_str("a → b");
        assert_eq!(
            encode(&arrow, LineEnding::Lf, Encoding::Windows1252),
            Err('→')
        );
    }

    #[test]
    fn mixed_endings_save_as_the_majority() {
        let (loaded, saved) = round_trip(b"a\r\nb\r\nc\n");
        assert!(loaded.mixed_eol);
        assert_eq!(saved, b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn binary_and_broken_files_open_read_only() {
        let read_only = |bytes: &[u8]| decode(PathBuf::from("/x"), bytes.to_vec()).read_only;
        assert!(
            read_only(b"ELF\0\x01\xFF").is_some(),
            "NUL bytes, not UTF-8: binary"
        );
        assert!(
            read_only(b"\xEF\xBB\xBFcaf\xE9").is_some(),
            "a UTF-8 BOM, then not UTF-8"
        );
        assert!(
            read_only(b"\xFF\xFEa\0b").is_some(),
            "UTF-16 of an odd length"
        );
        assert!(
            read_only(b"\xFF\xFE\x00\xD8").is_some(),
            "a lone UTF-16 surrogate"
        );
        assert!(read_only("café".as_bytes()).is_none());
    }

    #[test]
    fn crlf_split_across_rope_chunks_is_encoded_once() {
        // Long enough for ropey to split it into several chunks.
        let text = "line\n".repeat(10_000);
        let saved = encode(&Rope::from_str(&text), LineEnding::Crlf, Encoding::Utf8).unwrap();
        assert_eq!(saved, "line\r\n".repeat(10_000).as_bytes());
    }
}
