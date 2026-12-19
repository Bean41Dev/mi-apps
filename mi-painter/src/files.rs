//! Reading and writing pictures (PNG, JPEG, BMP) and the file dialogs, on background threads
//! that report through a channel.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use image::{ExtendedColorType, ImageEncoder};
use mi_kit::portal;

use crate::picture::{Picture, WHITE, over};

/// What the Open dialog offers.
const IMAGES: portal::Filter = (
    "Images (PNG, JPEG, BMP)",
    &["image/png", "image/jpeg", "image/bmp"],
);

/// What a file dialog was opened for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Open,
    SaveAs,
}

pub enum Done {
    Loaded {
        path: PathBuf,
        result: Result<Picture, String>,
    },
    Saved {
        path: PathBuf,
        /// The history's step count when the save started.
        state: usize,
        result: io::Result<()>,
    },
    /// Err: no file dialog (no portal); Ok(None): cancelled.
    Picked {
        pick: Pick,
        result: zbus::Result<Option<Vec<PathBuf>>>,
    },
    /// Files dropped on the window (on Wayland; X11 drops come through egui).
    Dropped(Vec<PathBuf>),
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

    pub fn sender(&self) -> Sender<Done> {
        self.tx.clone()
    }

    pub fn try_recv(&self) -> Option<Done> {
        self.rx.try_recv().ok()
    }

    fn spawn(&self, job: impl FnOnce() -> Done + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            if tx.send(job()).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub fn load(&self, path: PathBuf) {
        self.spawn(move || Done::Loaded {
            result: load(&path),
            path,
        });
    }

    pub fn save(&self, path: PathBuf, pic: Picture, quality: u8, state: usize) {
        self.spawn(move || Done::Saved {
            result: save(&path, &pic, quality),
            path,
            state,
        });
    }

    /// `name`: the file name Save As suggests.
    pub fn pick(&self, pick: Pick, folder: Option<PathBuf>, name: String) {
        self.spawn(move || {
            let folder = folder.as_deref();
            let result = match pick {
                Pick::Open => portal::open_files("Open", folder, &[IMAGES]),
                Pick::SaveAs => {
                    portal::save_file("Save As", folder, &name).map(|p| p.map(|p| vec![p]))
                }
            };
            Done::Picked { pick, result }
        });
    }
}

pub fn load(path: &Path) -> Result<Picture, String> {
    let image = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    Ok(Picture::from_rgba8(image.to_rgba8()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Png,
    Jpeg,
    Bmp,
}

/// The format a file name asks for, by its extension.
pub fn format_of(path: &Path) -> Option<Format> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(Format::Png),
        "jpg" | "jpeg" => Some(Format::Jpeg),
        "bmp" => Some(Format::Bmp),
        _ => None,
    }
}

/// `quality` (1..=100) is for JPEG, which has no transparency: those pixels go on white.
pub fn encode(pic: &Picture, format: Format, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let (w, h) = (pic.w as u32, pic.h as u32);
    let rgba: Vec<u8> = pic.px.iter().flatten().copied().collect();
    let result = match format {
        Format::Png => image::codecs::png::PngEncoder::new(&mut out).write_image(
            &rgba,
            w,
            h,
            ExtendedColorType::Rgba8,
        ),
        Format::Bmp => image::codecs::bmp::BmpEncoder::new(&mut out).write_image(
            &rgba,
            w,
            h,
            ExtendedColorType::Rgba8,
        ),
        Format::Jpeg => {
            let rgb: Vec<u8> = (pic.px.iter())
                .flat_map(|&p| {
                    let [r, g, b, _] = over(WHITE, p, 1.0);
                    [r, g, b]
                })
                .collect();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).write_image(
                &rgb,
                w,
                h,
                ExtendedColorType::Rgb8,
            )
        }
    };
    result.map_err(|e| e.to_string())?;
    Ok(out)
}

fn save(path: &Path, pic: &Picture, quality: u8) -> io::Result<()> {
    let format = format_of(path)
        .ok_or_else(|| io::Error::other("Pictures can be saved as .png, .jpg or .bmp."))?;
    let bytes = encode(pic, format, quality).map_err(io::Error::other)?;
    mi_kit::fs::write_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::CLEAR;

    #[test]
    fn png_and_bmp_keep_every_pixel_and_jpeg_puts_transparency_on_white() {
        let mut pic = Picture::new(3, 2, CLEAR);
        pic.set(0, 0, [255, 0, 0, 255]);
        pic.set(1, 0, [0, 0, 255, 128]);
        for format in [Format::Png, Format::Bmp] {
            let bytes = encode(&pic, format, 90).unwrap();
            let back = image::load_from_memory(&bytes).unwrap().to_rgba8();
            assert_eq!(Picture::from_rgba8(back), pic, "{format:?}");
        }
        let bytes = encode(&pic, Format::Jpeg, 95).unwrap();
        let back = Picture::from_rgba8(image::load_from_memory(&bytes).unwrap().to_rgba8());
        // Lossy: near white where it was transparent.
        assert!(back.get(2, 1).iter().all(|&c| c > 240));
    }

    #[test]
    fn the_extension_picks_the_format() {
        assert_eq!(format_of(Path::new("a/b.PNG")), Some(Format::Png));
        assert_eq!(format_of(Path::new("photo.jpeg")), Some(Format::Jpeg));
        assert_eq!(format_of(Path::new("x.gif")), None);
        assert_eq!(format_of(Path::new("noext")), None);
    }
}
