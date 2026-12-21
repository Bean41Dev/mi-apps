//! mi-painter: a simple paint program. One picture per window.

mod canvas;
mod doc;
mod draw;
mod files;
mod history;
mod picture;
mod selection;
mod settings;
mod text;

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, PointerButton, ViewportCommand};
use mi_kit::launch::run_in_background;
use mi_kit::recent::{self, Recent};
use mi_kit::theme::{self, ThemeChoice};
use mi_kit::update::Updates;
use mi_kit::wayland;
use mi_kit::widgets::{self, icon};

use canvas::{Canvas, Input, Overlay};
use doc::{Doc, Options, Tool};
use draw::ShapeFill;
use files::{Done, Jobs, Pick};
use picture::{CLEAR, Picture, Rgba, WHITE};
use settings::Settings;

fn main() -> eframe::Result {
    let paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .filter_map(|p| std::path::absolute(p).ok())
        .collect();
    if run_in_background() {
        return Ok(());
    }
    // One picture per window: the others get windows of their own.
    let mut paths = paths.into_iter();
    let first = paths.next();
    paths.for_each(open_window);
    // shortcut: every window opens where the last one closed (on X11 exactly on top of each
    // other); offset new windows if that bothers.
    let window = mi_kit::window::load("mi-painter");
    let options = eframe::NativeOptions {
        viewport: window.viewport(
            egui::ViewportBuilder::default()
                .with_title("mi-painter")
                .with_app_id("mi-painter")
                .with_min_inner_size([640.0, 420.0]),
            [1100.0, 760.0],
        ),
        ..Default::default()
    };
    eframe::run_native(
        "mi-painter",
        options,
        Box::new(|cc| {
            let settings = Settings::load();
            theme::small_corners(&cc.egui_ctx);
            theme::solid_scroll_bars(&cc.egui_ctx);
            widgets::add_icons(&cc.egui_ctx);
            settings.theme.apply(&cc.egui_ctx);
            theme::follow_system(&cc.egui_ctx, Arc::clone(&settings.theme));
            // Ctrl+plus/minus zoom the picture, not the whole window.
            cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
            let updates = Updates::new("mi-painter", env!("CARGO_PKG_VERSION"));
            if settings.check_updates {
                updates.check(&cc.egui_ctx);
            }
            let mut app = App::new(cc.egui_ctx.clone(), settings, updates);
            app.window = window;
            app.recent = Recent::load("mi-painter", RECENT);
            let sender = app.jobs.sender();
            app.wayland = wayland::start(cc, "mi-painter", move |paths| {
                let _ = sender.send(Done::Dropped(paths));
            });
            if let Some(path) = first {
                app.jobs.load(path);
            }
            Ok(Box::new(app))
        }),
    )
}

/// Opens `path` in a new mi-painter window.
fn open_window(path: PathBuf) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .arg(path)
            .stdin(std::process::Stdio::null())
            .spawn();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Command {
    New,
    Open,
    OpenRecent(usize),
    ClearRecent,
    Save,
    SaveAs,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Deselect,
    InvertSelection,
    Delete,
    Crop,
    Resize,
    CanvasSize,
    Rotate,
    /// Left to right (true) or top to bottom.
    Flip(bool),
    PasteNew,
    ZoomIn,
    ZoomOut,
    ActualSize,
    Fit,
    Grid,
    Tool(Tool),
    SwapColors,
    Bigger,
    Smaller,
}

const CMD: Modifiers = Modifiers::COMMAND;
const CMD_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);
const CMD_ALT: Modifiers = Modifiers::COMMAND.plus(Modifiers::ALT);

/// Checked in order, and a pattern without Shift also matches with Shift held, so the Shift
/// variants come first. Copy, cut and paste come as clipboard events.
const SHORTCUTS: [(Modifiers, Key, Command); 21] = [
    (CMD_ALT, Key::V, Command::PasteNew),
    (CMD_SHIFT, Key::S, Command::SaveAs),
    (CMD_SHIFT, Key::Z, Command::Redo),
    (CMD_SHIFT, Key::X, Command::Crop),
    (CMD_SHIFT, Key::R, Command::CanvasSize),
    (CMD, Key::N, Command::New),
    (CMD, Key::O, Command::Open),
    (CMD, Key::S, Command::Save),
    (CMD, Key::Q, Command::Quit),
    (CMD, Key::Z, Command::Undo),
    (CMD, Key::Y, Command::Redo),
    (CMD, Key::A, Command::SelectAll),
    (CMD, Key::D, Command::Deselect),
    (CMD, Key::I, Command::InvertSelection),
    (CMD, Key::R, Command::Resize),
    (CMD, Key::Plus, Command::ZoomIn),
    (CMD, Key::Equals, Command::ZoomIn),
    (CMD, Key::Minus, Command::ZoomOut),
    (CMD, Key::Num0, Command::ActualSize),
    (CMD, Key::B, Command::Fit),
    (Modifiers::NONE, Key::Delete, Command::Delete),
];

/// Single keys, only while nothing takes typing.
const KEYS: [(Key, Command); 13] = [
    (Key::S, Command::Tool(Tool::Select)),
    (Key::P, Command::Tool(Tool::Pencil)),
    (Key::B, Command::Tool(Tool::Brush)),
    (Key::E, Command::Tool(Tool::Eraser)),
    (Key::L, Command::Tool(Tool::Line)),
    (Key::R, Command::Tool(Tool::Rectangle)),
    (Key::O, Command::Tool(Tool::Ellipse)),
    (Key::F, Command::Tool(Tool::Fill)),
    (Key::K, Command::Tool(Tool::Picker)),
    (Key::T, Command::Tool(Tool::Text)),
    (Key::X, Command::SwapColors),
    (Key::CloseBracket, Command::Bigger),
    (Key::OpenBracket, Command::Smaller),
];

/// The tools in the tool strip: icon, name, key.
const TOOLS: [(Tool, &str, &str, &str); 10] = [
    (Tool::Select, icon::SELECTION, "Select", "S"),
    (Tool::Pencil, icon::PENCIL_SIMPLE, "Pencil", "P"),
    (Tool::Brush, icon::PAINT_BRUSH, "Brush", "B"),
    (Tool::Eraser, icon::ERASER, "Eraser", "E"),
    (Tool::Line, icon::LINE_SEGMENT, "Line", "L"),
    (Tool::Rectangle, icon::RECTANGLE, "Rectangle", "R"),
    (Tool::Ellipse, icon::CIRCLE, "Ellipse", "O"),
    (Tool::Fill, icon::PAINT_BUCKET, "Fill", "F"),
    (Tool::Picker, icon::EYEDROPPER, "Colour picker", "K"),
    (Tool::Text, icon::TEXT_T, "Text", "T"),
];

/// The palette under the picture: left click picks the primary colour, right the secondary.
const PALETTE: [Rgba; 28] = [
    [0, 0, 0, 255],
    [64, 64, 64, 255],
    [128, 128, 128, 255],
    [136, 0, 21, 255],
    [237, 28, 36, 255],
    [255, 127, 39, 255],
    [255, 242, 0, 255],
    [34, 177, 76, 255],
    [0, 162, 232, 255],
    [63, 72, 204, 255],
    [163, 73, 164, 255],
    [120, 72, 40, 255],
    [0, 80, 60, 255],
    [0, 0, 0, 0],
    [255, 255, 255, 255],
    [195, 195, 195, 255],
    [220, 220, 220, 255],
    [185, 122, 87, 255],
    [255, 174, 201, 255],
    [255, 201, 14, 255],
    [239, 228, 176, 255],
    [181, 230, 29, 255],
    [153, 217, 234, 255],
    [112, 146, 190, 255],
    [200, 191, 231, 255],
    [250, 210, 170, 255],
    [140, 220, 190, 255],
    [255, 255, 255, 128],
];

/// What to do once unsaved changes are saved or let go.
#[derive(Clone, Debug)]
enum After {
    Quit,
    New,
    Open,
    Load(PathBuf),
    /// The clipboard's image as a new picture.
    PasteNew(Picture),
}

/// How many Open Recent keeps.
const RECENT: usize = 10;

/// How a dialog was answered: its main button, its other one ("Don't Save"), or Cancel.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Ok,
    Other,
    Cancel,
}

enum Dialog {
    New {
        w: usize,
        h: usize,
        transparent: bool,
    },
    Resize {
        w: usize,
        h: usize,
        keep_ratio: bool,
    },
    CanvasSize {
        w: usize,
        h: usize,
        /// Where the picture goes: 0..3 across, 0..3 down.
        anchor: (usize, usize),
    },
    /// Clockwise, 0..360; the preview is turned from a small copy of the picture.
    Rotate {
        angle: u32,
        thumb: Picture,
        preview: Option<(u32, egui::TextureHandle)>,
    },
    Jpeg(PathBuf),
    Unsaved(After),
    /// A pasted image bigger than the picture.
    TooBig(Picture),
    /// No file dialog: type the path.
    PathBox(Pick, String),
}

struct App {
    ctx: egui::Context,
    doc: Doc,
    canvas: Canvas,
    tool: Tool,
    /// The tool options; `size` is the current tool's.
    opts: Options,
    /// Each tool's size, by `Tool as usize`, while another tool is chosen.
    sizes: [f32; 10],
    /// Primary (left button) and secondary (right button).
    colors: [Rgba; 2],
    /// Their hex fields in the colour pickers, while typed in.
    hex: [String; 2],
    /// Which button pressed the gesture being dragged.
    button: PointerButton,
    grid: bool,
    jobs: Jobs,
    settings: Settings,
    settings_open: bool,
    updates: Updates,
    wayland: Option<wayland::Wayland>,
    dialog: Option<Dialog>,
    errors: Vec<String>,
    /// Waiting for a save to finish, then this.
    after_save: Option<After>,
    jpeg_quality: u8,
    /// Closing is allowed (unsaved changes were dealt with).
    quitting: bool,
    window_title: String,
    /// The window's size and place, saved on exit.
    window: mi_kit::window::Window,
    recent: Recent,
    /// The next pasted image becomes a new picture (Paste as New Picture asked for it).
    paste_new: bool,
}

impl App {
    fn new(ctx: egui::Context, settings: Settings, updates: Updates) -> Self {
        Self {
            ctx: ctx.clone(),
            doc: Doc::new(Picture::new(800, 600, WHITE), None),
            canvas: Canvas::new(),
            tool: Tool::Brush,
            opts: Options::default(),
            sizes: std::array::from_fn(|i| match i == Tool::Text as usize {
                true => 24.0,
                false => Options::default().size,
            }),
            colors: [[0, 0, 0, 255], WHITE],
            hex: Default::default(),
            button: PointerButton::Primary,
            grid: false,
            jobs: Jobs::new(ctx),
            settings,
            settings_open: false,
            updates,
            wayland: None,
            dialog: None,
            errors: Vec::new(),
            after_save: None,
            jpeg_quality: 90,
            quitting: false,
            window_title: String::new(),
            window: Default::default(),
            // Not saved anywhere until `main` loads the real one: tests stay off it.
            recent: Recent::default(),
            paste_new: false,
        }
    }

    fn title(&self) -> String {
        match &self.doc.path {
            Some(p) => p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
            None => "Untitled".into(),
        }
    }

    /// Does `after` now, or first asks what to do with unsaved changes.
    fn guard(&mut self, after: After) {
        if self.doc.is_dirty() {
            self.dialog = Some(Dialog::Unsaved(after));
        } else {
            self.proceed(after);
        }
    }

    fn proceed(&mut self, after: After) {
        match after {
            After::Quit => {
                self.quitting = true;
                self.ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            After::New => {
                let (w, h) = (self.doc.pic.w, self.doc.pic.h);
                self.dialog = Some(Dialog::New {
                    w,
                    h,
                    transparent: false,
                });
            }
            After::Open => {
                let folder = self.folder();
                self.jobs.pick(Pick::Open, folder, String::new());
            }
            After::Load(path) => self.jobs.load(path),
            After::PasteNew(pic) => self.open_doc(pic, None),
        }
    }

    /// Puts `path` at the top of Open Recent, keeping what other windows added.
    fn remember(&mut self, path: &std::path::Path) {
        self.recent.reload();
        self.recent.add(path);
    }

    /// Where file dialogs start: the picture's folder.
    fn folder(&self) -> Option<PathBuf> {
        self.doc
            .path
            .as_ref()
            .and_then(|p| p.parent().map(PathBuf::from))
    }

    fn open_doc(&mut self, pic: Picture, path: Option<PathBuf>) {
        self.doc = Doc::new(pic, path);
        self.canvas.reset();
    }

    fn save(&mut self, save_as: bool) {
        self.doc.commit();
        match (&self.doc.path, save_as) {
            (Some(path), false) if files::format_of(path).is_some() => self.save_to(path.clone()),
            _ => {
                let name = match &self.doc.path {
                    Some(p) => p
                        .with_extension("png")
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned()),
                    None => None,
                };
                let name = name.unwrap_or_else(|| "Untitled.png".into());
                let folder = self.folder();
                self.jobs.pick(Pick::SaveAs, folder, name);
            }
        }
    }

    /// Saves to `path`, asking the quality first for JPEG.
    fn save_to(&mut self, path: PathBuf) {
        match files::format_of(&path) {
            Some(files::Format::Jpeg) => self.dialog = Some(Dialog::Jpeg(path)),
            _ => self.write(path),
        }
    }

    fn write(&mut self, path: PathBuf) {
        let state = self.doc.history.steps();
        self.jobs
            .save(path, self.doc.pic.clone(), self.jpeg_quality, state);
    }

    /// A save failed or was cancelled: whatever was to follow doesn't.
    fn cancel_after(&mut self) {
        if matches!(self.after_save.take(), Some(After::Quit)) {
            self.updates.cancel_restart();
        }
    }

    fn finished_jobs(&mut self) {
        while let Some(done) = self.jobs.try_recv() {
            match done {
                Done::Loaded { path, result } => match result {
                    Ok(pic) => {
                        self.remember(&path);
                        self.open_doc(pic, Some(path));
                    }
                    Err(e) => {
                        // E.g. a recent file that was deleted or moved since.
                        if !path.exists() {
                            self.recent.remove(&path);
                        }
                        self.errors
                            .push(format!("Couldn't open {}:\n{e}", path.display()));
                    }
                },
                Done::Saved {
                    path,
                    state,
                    result,
                } => match result {
                    Ok(()) => {
                        self.remember(&path);
                        self.doc.path = Some(path);
                        self.doc.history.mark_saved_at(state);
                        if let Some(after) = self.after_save.take() {
                            self.proceed(after);
                        }
                    }
                    Err(e) => {
                        self.errors
                            .push(format!("Couldn't save {}:\n{e}", path.display()));
                        self.cancel_after();
                    }
                },
                Done::Picked { pick, result } => match result {
                    Ok(Some(paths)) => self.picked(pick, paths),
                    Ok(None) => {
                        if pick == Pick::SaveAs {
                            self.cancel_after();
                        }
                    }
                    Err(_) => {
                        let text = self.folder().map(|f| f.join("")).unwrap_or_default();
                        self.dialog = Some(Dialog::PathBox(pick, text.display().to_string()));
                    }
                },
                Done::Dropped(paths) => self.open_paths(paths),
            }
        }
    }

    fn picked(&mut self, pick: Pick, paths: Vec<PathBuf>) {
        match pick {
            Pick::Open => self.open_paths(paths),
            Pick::SaveAs => {
                let Some(mut path) = paths.into_iter().next() else {
                    return;
                };
                // No extension, or one we can't write: PNG.
                if files::format_of(&path).is_none() {
                    let mut name = path.file_name().unwrap_or_default().to_os_string();
                    name.push(".png");
                    path.set_file_name(name);
                }
                self.save_to(path);
            }
        }
    }

    /// The first in this window, the others in new ones.
    fn open_paths(&mut self, paths: Vec<PathBuf>) {
        let mut paths = paths.into_iter();
        if let Some(first) = paths.next() {
            self.guard(After::Load(first));
        }
        paths.for_each(open_window);
    }

    fn set_tool(&mut self, tool: Tool) {
        if tool != Tool::Select || self.doc.typing() {
            self.doc.commit();
        }
        self.sizes[self.tool as usize] = self.opts.size;
        self.opts.size = self.sizes[tool as usize];
        self.tool = tool;
    }

    fn run(&mut self, ctx: &egui::Context, command: Command) {
        match command {
            Command::New => self.guard(After::New),
            Command::Open => self.guard(After::Open),
            Command::Save => self.save(false),
            Command::SaveAs => self.save(true),
            Command::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
            Command::Undo => self.doc.undo(),
            Command::Redo => self.doc.redo(),
            Command::Copy | Command::Cut => {
                let pic = self.doc.copy();
                ctx.copy_image(pic.color_image(pic.area()));
                if command == Command::Cut {
                    self.doc.delete();
                }
            }
            Command::Paste => ctx.send_viewport_cmd(ViewportCommand::RequestPaste),
            Command::PasteNew => {
                self.paste_new = true;
                ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
            }
            Command::OpenRecent(i) => {
                if let Some(path) = self.recent.paths().get(i).cloned() {
                    self.guard(After::Load(path));
                }
            }
            Command::ClearRecent => self.recent.clear(),
            Command::Flip(horizontal) => {
                let flipped = self.doc.pic.flipped(horizontal);
                self.doc.replace(flipped);
            }
            Command::SelectAll => {
                self.set_tool(Tool::Select);
                self.doc.select_all();
            }
            Command::Deselect => self.doc.deselect(),
            Command::InvertSelection => self.doc.invert_selection(),
            Command::Delete => self.doc.delete(),
            Command::Crop => self.doc.crop_to_selection(),
            Command::Resize => {
                let (w, h) = (self.doc.pic.w, self.doc.pic.h);
                self.dialog = Some(Dialog::Resize {
                    w,
                    h,
                    keep_ratio: true,
                });
            }
            Command::CanvasSize => {
                let (w, h) = (self.doc.pic.w, self.doc.pic.h);
                self.dialog = Some(Dialog::CanvasSize {
                    w,
                    h,
                    anchor: (1, 1),
                });
            }
            Command::Rotate => {
                let pic = &self.doc.pic;
                let scale = (160.0 / pic.w.max(pic.h) as f32).min(1.0);
                let (w, h) = (
                    (pic.w as f32 * scale).round(),
                    (pic.h as f32 * scale).round(),
                );
                self.dialog = Some(Dialog::Rotate {
                    angle: 90,
                    thumb: pic.resized((w as usize).max(1), (h as usize).max(1)),
                    preview: None,
                });
            }
            Command::ZoomIn => self.canvas.zoom_in(true),
            Command::ZoomOut => self.canvas.zoom_in(false),
            Command::ActualSize => self.canvas.actual_size(),
            Command::Fit => self.canvas.fit(),
            Command::Grid => self.grid = !self.grid,
            Command::Tool(tool) => self.set_tool(tool),
            Command::SwapColors => self.colors.swap(0, 1),
            Command::Bigger => self.opts.size = (self.opts.size + 1.0).min(500.0),
            Command::Smaller => self.opts.size = (self.opts.size - 1.0).max(1.0),
        }
    }

    /// A pasted image: floating at the top left of the view, ready to drag into place.
    fn paste(&mut self, pic: Picture) {
        self.doc.commit();
        if pic.w > self.doc.pic.w || pic.h > self.doc.pic.h {
            self.dialog = Some(Dialog::TooBig(pic));
            return;
        }
        let (x, y) = self.canvas.visible_origin();
        let (x, y) = (
            x.min((self.doc.pic.w - pic.w) as isize),
            y.min((self.doc.pic.h - pic.h) as isize),
        );
        self.set_tool(Tool::Select);
        self.doc.paste(pic, x, y);
    }

    fn modal_open(&self) -> bool {
        self.dialog.is_some()
            || !self.errors.is_empty()
            || self.settings_open
            || self.updates.is_open()
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let mut command = None;
        let mut grid = self.grid;
        let mut item = |ui: &mut egui::Ui, label: &str, keys: &str, c: Command| {
            if ui
                .add(egui::Button::new(label).shortcut_text(keys))
                .clicked()
            {
                command = Some(c);
            }
        };
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                item(ui, "New…", "Ctrl+N", Command::New);
                item(ui, "Open…", "Ctrl+O", Command::Open);
                ui.menu_button("Open Recent", |ui| {
                    let paths = self.recent.paths();
                    if paths.is_empty() {
                        ui.add_enabled(false, egui::Button::new("No recent files"));
                    }
                    for (i, path) in paths.iter().enumerate() {
                        item(ui, &recent::menu_path(path), "", Command::OpenRecent(i));
                    }
                    if !paths.is_empty() {
                        ui.separator();
                        item(ui, "Clear Recent", "", Command::ClearRecent);
                    }
                });
                item(ui, "Save", "Ctrl+S", Command::Save);
                item(ui, "Save As…", "Ctrl+Shift+S", Command::SaveAs);
                ui.separator();
                item(ui, "Quit", "Ctrl+Q", Command::Quit);
            });
            ui.menu_button("Edit", |ui| {
                item(ui, "Undo", "Ctrl+Z", Command::Undo);
                item(ui, "Redo", "Ctrl+Y", Command::Redo);
                ui.separator();
                item(ui, "Cut", "Ctrl+X", Command::Cut);
                item(ui, "Copy", "Ctrl+C", Command::Copy);
                item(ui, "Paste", "Ctrl+V", Command::Paste);
                item(ui, "Paste as New Picture", "Ctrl+Alt+V", Command::PasteNew);
                item(ui, "Erase Selection", "Delete", Command::Delete);
                ui.separator();
                item(ui, "Select All", "Ctrl+A", Command::SelectAll);
                item(ui, "Deselect", "Ctrl+D", Command::Deselect);
                item(ui, "Invert Selection", "Ctrl+I", Command::InvertSelection);
            });
            ui.menu_button("View", |ui| {
                item(ui, "Zoom In", "Ctrl++", Command::ZoomIn);
                item(ui, "Zoom Out", "Ctrl+-", Command::ZoomOut);
                item(ui, "Actual Size", "Ctrl+0", Command::ActualSize);
                item(ui, "Fit to Window", "Ctrl+B", Command::Fit);
                ui.separator();
                ui.checkbox(&mut grid, "Pixel Grid");
            });
            ui.menu_button("Image", |ui| {
                item(ui, "Crop to Selection", "Ctrl+Shift+X", Command::Crop);
                item(ui, "Resize…", "Ctrl+R", Command::Resize);
                item(ui, "Canvas Size…", "Ctrl+Shift+R", Command::CanvasSize);
                item(ui, "Rotate…", "", Command::Rotate);
                item(ui, "Flip Horizontal", "", Command::Flip(true));
                item(ui, "Flip Vertical", "", Command::Flip(false));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::gear_button(ui).on_hover_text("Settings").clicked() {
                    self.settings_open = true;
                }
                self.updates.version_label(ui);
            });
        });
        if grid != self.grid {
            command = Some(Command::Grid);
        }
        command
    }

    /// File and history buttons, then the current tool's options.
    fn toolbar(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let mut command = None;
        let doc = &self.doc;
        let (can_save, can_undo, can_redo) = (
            doc.is_dirty(),
            doc.history.can_undo(),
            doc.history.can_redo(),
        );
        ui.horizontal(|ui| {
            let mut button = |ui: &mut egui::Ui, glyph, hint: &str, enabled, c| {
                let text = egui::RichText::new(glyph).size(16.0);
                let b = egui::Button::new(text).frame_when_inactive(false);
                if ui.add_enabled(enabled, b).on_hover_text(hint).clicked() {
                    command = Some(c);
                }
            };
            button(ui, icon::FILE_PLUS, "New (Ctrl+N)", true, Command::New);
            button(ui, icon::FOLDER_OPEN, "Open (Ctrl+O)", true, Command::Open);
            button(
                ui,
                icon::FLOPPY_DISK,
                "Save (Ctrl+S)",
                can_save,
                Command::Save,
            );
            ui.separator();
            button(
                ui,
                icon::ARROW_COUNTER_CLOCKWISE,
                "Undo (Ctrl+Z)",
                can_undo,
                Command::Undo,
            );
            button(
                ui,
                icon::ARROW_CLOCKWISE,
                "Redo (Ctrl+Y)",
                can_redo,
                Command::Redo,
            );
            ui.separator();
            self.tool_options(ui);
        });
        command
    }

    fn tool_options(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.opts;
        let sized = matches!(
            self.tool,
            Tool::Brush | Tool::Eraser | Tool::Line | Tool::Rectangle | Tool::Ellipse | Tool::Text
        );
        if sized {
            ui.label("Size");
            let field = ui.add(
                egui::DragValue::new(&mut o.size)
                    .range(1.0..=500.0)
                    .speed(0.2)
                    .suffix(" px"),
            );
            wheel(ui, field, &mut o.size, 1.0..=500.0)
                .on_hover_text("Smaller and bigger: [ and ], or the mouse wheel");
            ui.checkbox(&mut o.smooth, "Smooth edges");
        }
        match self.tool {
            Tool::Rectangle | Tool::Ellipse => {
                ui.separator();
                for (fill, label, hint) in [
                    (
                        ShapeFill::Outline,
                        "Outline",
                        "The outline in the colour of the button",
                    ),
                    (
                        ShapeFill::Filled,
                        "Filled",
                        "Filled with the colour of the button",
                    ),
                    (
                        ShapeFill::Both,
                        "Both",
                        "The outline in the colour of the button, filled with the other colour",
                    ),
                ] {
                    ui.selectable_value(&mut o.fill, fill, label)
                        .on_hover_text(hint);
                }
            }
            Tool::Fill => {
                ui.label("Tolerance");
                let field = ui.add(egui::Slider::new(&mut o.tolerance, 0..=100).suffix(" %"));
                wheel(ui, field, &mut o.tolerance, 0..=100);
            }
            Tool::Pencil => {
                ui.weak("One pixel in exactly the colour");
            }
            Tool::Picker => {
                ui.weak("Click: primary colour; right-click: secondary");
            }
            Tool::Text => {
                ui.separator();
                ui.weak(match self.doc.typing() {
                    true => "Enter: a new line; drag the handle to move it; Esc or a click elsewhere: done",
                    false => "Click where the text goes, then type",
                });
            }
            Tool::Select => {
                let invert = egui::Button::new("Invert selection");
                let can = self.doc.selection().is_some();
                if ui
                    .add_enabled(can, invert)
                    .on_hover_text("Ctrl+I")
                    .clicked()
                {
                    self.doc.invert_selection();
                }
                ui.separator();
                let mods = ui.input(|i| i.modifiers);
                let on_handle = self.canvas.hover.is_some_and(|p| self.on_handle(p));
                if let Some(text) = self.doc.adjusting() {
                    ui.label(text);
                } else if on_handle {
                    ui.weak(
                        "Handle: drag to move, Shift+drag to resize, Alt+drag sideways to rotate \
                         (Ctrl: a copy)",
                    );
                } else if mods.shift {
                    ui.label("Adding to the selection (Shift)");
                } else if mods.alt {
                    ui.label("Taking away from the selection (Alt)");
                } else {
                    ui.weak(
                        "Drag to select; Shift+drag adds, Alt+drag takes away; drag inside \
                         the selection to move it (Ctrl: a copy)",
                    );
                }
            }
            Tool::Brush | Tool::Eraser | Tool::Line => {}
        }
        if self.tool == Tool::Line {
            ui.weak("Shift: 15° steps");
        } else if matches!(self.tool, Tool::Rectangle | Tool::Ellipse) {
            ui.weak("Shift: square / circle");
        }
    }

    /// The tools, and the primary and secondary colour.
    fn tool_strip(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let mut command = None;
        ui.add_space(6.0);
        for (tool, glyph, name, key) in TOOLS {
            let text = egui::RichText::new(glyph).size(20.0);
            let b =
                egui::Button::selectable(self.tool == tool, text).min_size(egui::vec2(36.0, 32.0));
            if ui.add(b).on_hover_text(format!("{name} ({key})")).clicked() {
                command = Some(Command::Tool(tool));
            }
        }
        ui.add_space(12.0);
        for (i, name) in [
            "Primary colour (left button)",
            "Secondary colour (right button)",
        ]
        .into_iter()
        .enumerate()
        {
            color_well(ui, i, &mut self.colors[i], &mut self.hex[i], name);
        }
        if ui
            .add(egui::Button::new(icon::ARROWS_LEFT_RIGHT).frame_when_inactive(false))
            .on_hover_text("Swap colours (X)")
            .clicked()
        {
            command = Some(Command::SwapColors);
        }
        command
    }

    fn palette(&mut self, ui: &mut egui::Ui) {
        let size = egui::vec2(18.0, 18.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
            ui.vertical(|ui| {
                for row in PALETTE.chunks(14) {
                    ui.horizontal(|ui| {
                        for &c in row {
                            let (rect, response) =
                                ui.allocate_exact_size(size, egui::Sense::click());
                            let [r, g, b, a] = c;
                            let color = egui::Color32::from_rgba_unmultiplied(r, g, b, a);
                            egui::color_picker::show_color_at(ui.painter(), color, rect);
                            let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                            ui.painter()
                                .rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
                            let response = response.on_hover_text(match a {
                                0 => "Transparent".to_owned(),
                                255 => format!("#{r:02X}{g:02X}{b:02X}"),
                                _ => format!(
                                    "#{r:02X}{g:02X}{b:02X}, {} % opaque",
                                    a as u32 * 100 / 255
                                ),
                            });
                            if response.clicked() {
                                self.colors[0] = c;
                            }
                            if response.secondary_clicked() {
                                self.colors[1] = c;
                            }
                        }
                    });
                }
            });
        });
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.style_mut().interaction.selectable_labels = false;
        ui.horizontal(|ui| {
            let mut parts = Vec::new();
            if let Some(p) = self.canvas.hover {
                parts.push(format!("{}, {}", p.x.floor(), p.y.floor()));
            }
            if let Some((_, _, w, h)) = self.doc.selection() {
                parts.push(format!("Selection {w} × {h}"));
            }
            for (i, part) in parts.into_iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                ui.label(part);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("{:.0} %", self.canvas.zoom * 100.0));
                ui.separator();
                ui.label(format!("{} × {}", self.doc.pic.w, self.doc.pic.h));
            });
        });
    }

    /// The handle shown, in picture coordinates: the selection's with the Select tool, or
    /// the text's while typing, just off its box's bottom right corner.
    fn handle(&self) -> Option<egui::Pos2> {
        match self.tool {
            Tool::Select => self.doc.handle(),
            Tool::Text => {
                let off = canvas::HANDLE * 0.7 / self.canvas.zoom;
                self.doc.text_corner().map(|c| c + egui::vec2(off, off))
            }
            _ => None,
        }
    }

    /// Whether picture point `p` is on the handle (a little bigger on screen than drawn, to be
    /// easy to hit).
    fn on_handle(&self, p: egui::Pos2) -> bool {
        let reach = (canvas::HANDLE + 2.0) / self.canvas.zoom;
        self.handle().is_some_and(|h| h.distance(p) <= reach)
    }

    /// Pointer input from the canvas to the document.
    fn canvas_input(&mut self, inputs: Vec<Input>) {
        for input in inputs {
            match input {
                Input::Press(p, button, modifiers) => {
                    self.button = button;
                    let i = usize::from(button == PointerButton::Secondary);
                    let colors = [self.colors[i], self.colors[1 - i]];
                    if self.tool == Tool::Select && self.on_handle(p) {
                        self.doc.press_handle(p, modifiers, self.canvas.zoom);
                    } else if self.tool == Tool::Text && self.on_handle(p) {
                        self.doc.press_text_handle(p);
                    } else if let Some(c) =
                        self.doc.press(self.tool, self.opts, p, colors, modifiers)
                    {
                        self.colors[i] = c;
                    }
                }
                Input::Drag(p, modifiers) => self.doc.drag(p, modifiers.shift),
                Input::Release(p) => self.doc.release(p),
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.updates.show(ctx) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.settings_open {
            self.settings_open = settings_modal(ctx, &mut self.settings, &self.updates);
        }
        if let Some(error) = self.errors.first() {
            let modal = egui::Modal::new(egui::Id::unique("error")).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(error);
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.button("OK").clicked()
                })
                .inner
            });
            if modal.inner || modal.should_close() {
                self.errors.remove(0);
            }
            return;
        }
        let title = self.title();
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut answer = None;
        let id = egui::Id::unique("dialog");
        let modal = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_min_width(300.0);
            // Right to left: Cancel, then the other answer (if any), then the main one.
            let mut buttons = |ui: &mut egui::Ui, ok: &str, other: Option<&str>| {
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        answer = Some(Answer::Cancel);
                    }
                    if let Some(other) = other
                        && ui.button(other).clicked()
                    {
                        answer = Some(Answer::Other);
                    }
                    if ui.button(ok).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        answer = Some(Answer::Ok);
                    }
                });
            };
            match dialog {
                Dialog::New { w, h, transparent } => {
                    ui.strong("New picture");
                    size_fields(ui, w, h, None);
                    ui.horizontal(|ui| {
                        ui.label("Background");
                        ui.selectable_value(transparent, false, "White");
                        ui.selectable_value(transparent, true, "Transparent");
                    });
                    buttons(ui, "Create", None);
                }
                Dialog::Resize { w, h, keep_ratio } => {
                    ui.strong("Resize picture");
                    ui.weak("Scales the whole picture.");
                    let ratio = keep_ratio.then_some(self.doc.pic.w as f32 / self.doc.pic.h as f32);
                    size_fields(ui, w, h, ratio);
                    ui.checkbox(keep_ratio, "Keep proportions");
                    buttons(ui, "Resize", None);
                }
                Dialog::CanvasSize { w, h, anchor } => {
                    ui.strong("Canvas size");
                    ui.weak(
                        "Adds transparent space or cuts off the edges; the picture isn't scaled.",
                    );
                    size_fields(ui, w, h, None);
                    ui.horizontal(|ui| {
                        ui.label("Picture at");
                        egui::Grid::new("anchor")
                            .spacing([2.0, 2.0])
                            .show(ui, |ui| {
                                for y in 0..3 {
                                    for x in 0..3 {
                                        let on = *anchor == (x, y);
                                        let b = egui::Button::new(if on { "●" } else { "" })
                                            .selected(on)
                                            .min_size(egui::vec2(22.0, 22.0));
                                        if ui.add(b).clicked() {
                                            *anchor = (x, y);
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                    buttons(ui, "OK", None);
                }
                Dialog::Rotate {
                    angle,
                    thumb,
                    preview,
                } => {
                    ui.strong("Rotate picture clockwise");
                    ui.horizontal(|ui| {
                        for a in (45..360).step_by(45) {
                            ui.selectable_value(angle, a, format!("{a}°"));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Angle");
                        let field = ui.add(egui::DragValue::new(angle).range(0..=359).suffix("°"));
                        wheel(ui, field, angle, 0..=359);
                    });
                    if preview.as_ref().is_none_or(|(a, _)| a != angle) {
                        let turned = thumb.rotated(*angle);
                        let image = turned.color_image(turned.area());
                        let tex = ui.ctx().load_texture(
                            "rotate_preview",
                            image,
                            egui::TextureOptions::LINEAR,
                        );
                        *preview = Some((*angle, tex));
                    }
                    if let Some((_, tex)) = preview {
                        preview_box(ui, tex);
                    }
                    let (w, h) = picture::rotated_size(self.doc.pic.w, self.doc.pic.h, *angle);
                    ui.label(format!("New size: {w} × {h}"));
                    if *angle % 90 != 0 {
                        ui.weak("The canvas grows to fit; the new corners are transparent.");
                    }
                    buttons(ui, "Rotate", None);
                }
                Dialog::Jpeg(path) => {
                    ui.strong(format!(
                        "Save {} as JPEG",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ));
                    let field =
                        ui.add(egui::Slider::new(&mut self.jpeg_quality, 1..=100).text("Quality"));
                    wheel(ui, field, &mut self.jpeg_quality, 1..=100);
                    if self.doc.pic.has_transparency() {
                        ui.weak("JPEG has no transparency: transparent parts become white.");
                    }
                    buttons(ui, "Save", None);
                }
                Dialog::Unsaved(_) => {
                    ui.strong(format!("Save changes to {title}?"));
                    ui.label("Your changes are lost if you don't save them.");
                    buttons(ui, "Save", Some("Don't Save"));
                }
                Dialog::TooBig(pic) => {
                    ui.strong("The pasted image is bigger than the picture");
                    ui.label(format!(
                        "It's {} × {}; the picture is {} × {}.",
                        pic.w, pic.h, self.doc.pic.w, self.doc.pic.h
                    ));
                    buttons(ui, "Make the Canvas Bigger", Some("Keep the Size"));
                }
                Dialog::PathBox(pick, text) => {
                    ui.strong(match pick {
                        Pick::Open => "Open picture",
                        Pick::SaveAs => "Save as",
                    });
                    let field = ui.add(egui::TextEdit::singleline(text).desired_width(420.0));
                    if !field.has_focus() {
                        field.request_focus();
                    }
                    ui.weak("No file dialog is available on this desktop; type the full path.");
                    buttons(ui, "OK", None);
                }
            }
        });
        if answer.is_none() && modal.should_close() {
            answer = Some(Answer::Cancel);
        }
        let Some(answer) = answer else { return };
        let dialog = self.dialog.take().expect("open");
        self.answered(dialog, answer);
    }

    fn answered(&mut self, dialog: Dialog, answer: Answer) {
        let ok = answer == Answer::Ok;
        match (dialog, answer) {
            (Dialog::Unsaved(after), Answer::Ok) => {
                self.after_save = Some(after);
                self.save(false);
            }
            (Dialog::Unsaved(after), Answer::Other) => self.proceed(after),
            (Dialog::Unsaved(After::Quit), Answer::Cancel) => self.updates.cancel_restart(),
            (Dialog::TooBig(pic), Answer::Ok) => {
                let (w, h) = (self.doc.pic.w.max(pic.w), self.doc.pic.h.max(pic.h));
                let grown = self.doc.pic.on_canvas(w, h, 0, 0, self.colors[1]);
                self.doc.replace(grown);
                self.set_tool(Tool::Select);
                self.doc.paste(pic, 0, 0);
            }
            (Dialog::TooBig(pic), Answer::Other) => {
                let (x, y) = self.canvas.visible_origin();
                self.set_tool(Tool::Select);
                self.doc.paste(pic, x, y);
            }
            (dialog, _) if !ok => {
                if matches!(dialog, Dialog::Jpeg(_) | Dialog::PathBox(Pick::SaveAs, _)) {
                    self.cancel_after();
                }
            }
            (Dialog::New { w, h, transparent }, _) => {
                let fill = if transparent { CLEAR } else { WHITE };
                self.open_doc(Picture::new(w, h, fill), None);
            }
            (Dialog::Resize { w, h, .. }, _) => {
                if (w, h) != (self.doc.pic.w, self.doc.pic.h) {
                    let resized = self.doc.pic.resized(w, h);
                    self.doc.replace(resized);
                }
            }
            (Dialog::CanvasSize { w, h, anchor }, _) => {
                let pic = &self.doc.pic;
                let place = |room: usize, size: usize, at: usize| {
                    (room as isize - size as isize) * at as isize / 2
                };
                let (x, y) = (place(w, pic.w, anchor.0), place(h, pic.h, anchor.1));
                if (w, h, x, y) != (pic.w, pic.h, 0, 0) {
                    let grown = pic.on_canvas(w, h, x, y, CLEAR);
                    self.doc.replace(grown);
                }
            }
            (Dialog::Rotate { angle, .. }, _) => {
                if angle % 360 != 0 {
                    let turned = self.doc.pic.rotated(angle);
                    self.doc.replace(turned);
                }
            }
            (Dialog::Jpeg(path), _) => self.write(path),
            (Dialog::PathBox(pick, text), _) => {
                let path = PathBuf::from(text.trim());
                if !text.trim().is_empty() {
                    self.picked(pick, vec![path]);
                }
            }
            // Cancelled: nothing to do.
            _ => {}
        }
    }
}

/// A colour swatch that opens a colour picker with a hex field.
fn color_well(ui: &mut egui::Ui, salt: usize, color: &mut Rgba, hex: &mut String, hint: &str) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(36.0, 22.0), egui::Sense::click());
    let [r, g, b, a] = *color;
    let shown = egui::Color32::from_rgba_unmultiplied(r, g, b, a);
    egui::color_picker::show_color_at(ui.painter(), shown, rect);
    let stroke = ui.visuals().widgets.inactive.fg_stroke;
    ui.painter()
        .rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
    let response = response.on_hover_text(hint);
    egui::Popup::menu(&response)
        .id(egui::Id::unique(("color_well", salt)))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().slider_width = 275.0;
            let mut c = shown;
            let alpha = egui::color_picker::Alpha::OnlyBlend;
            if egui::color_picker::color_picker_color32(ui, &mut c, alpha) {
                *color = c.to_srgba_unmultiplied();
            }
            ui.horizontal(|ui| {
                ui.label("Hex");
                let field = egui::TextEdit::singleline(hex)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(90.0);
                let field = ui
                    .add(field)
                    .on_hover_text("#RRGGBB, #RGB, or #RRGGBBAA with opacity");
                if !field.has_focus() {
                    *hex = to_hex(*color);
                } else if field.changed()
                    && let Some(c) = parse_hex(hex)
                {
                    *color = c;
                }
            });
        });
}

/// `#RRGGBB`, or `#RRGGBBAA` when not fully opaque.
fn to_hex([r, g, b, a]: Rgba) -> String {
    match a {
        255 => format!("#{r:02X}{g:02X}{b:02X}"),
        a => format!("#{r:02X}{g:02X}{b:02X}{a:02X}"),
    }
}

/// `#RGB`, `#RRGGBB` or `#RRGGBBAA`, with or without the `#`.
fn parse_hex(text: &str) -> Option<Rgba> {
    let t = text.trim().trim_start_matches('#');
    if !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&t[i..i + 2], 16).ok();
    match t.len() {
        3 => {
            let d = |i: usize| u8::from_str_radix(&t[i..i + 1], 16).ok().map(|v| v * 17);
            Some([d(0)?, d(1)?, d(2)?, 255])
        }
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

/// A picture shrunk to fit a 180-point box, on a checkerboard for its transparent parts.
fn preview_box(ui: &mut egui::Ui, tex: &egui::TextureHandle) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(180.0, 180.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let (light, dark) = (egui::Color32::from_gray(204), egui::Color32::from_gray(153));
    for row in 0..(rect.height() / 8.0).ceil() as usize {
        for col in 0..(rect.width() / 8.0).ceil() as usize {
            let at = rect.min + egui::vec2(col as f32, row as f32) * 8.0;
            let color = if (row + col) % 2 == 0 { light } else { dark };
            painter.rect_filled(
                egui::Rect::from_min_size(at, egui::vec2(8.0, 8.0)),
                0.0,
                color,
            );
        }
    }
    let size = tex.resolution_vec2();
    let scale = (rect.width() / size.x).min(rect.height() / size.y);
    let shown = egui::Rect::from_center_size(rect.center(), size * scale);
    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    painter.image(tex.id(), shown, uv, egui::Color32::WHITE);
}

/// Lets the mouse wheel over a number field step `value` by one within `range`: up for more.
/// A touchpad steps once per line's worth of scrolling.
fn wheel<T: egui::emath::Numeric>(
    ui: &egui::Ui,
    mut field: egui::Response,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
) -> egui::Response {
    if !field.hovered() {
        return field;
    }
    let speed = ui.ctx().options(|o| o.input_options.line_scroll_speed);
    let lines: f32 = ui.input(|i| {
        i.events
            .iter()
            .map(|e| match e {
                egui::Event::MouseWheel { unit, delta, .. } => match unit {
                    egui::MouseWheelUnit::Line => delta.y,
                    egui::MouseWheelUnit::Point => delta.y / speed,
                    egui::MouseWheelUnit::Page => delta.y * 10.0,
                },
                _ => 0.0,
            })
            .sum()
    });
    if lines == 0.0 {
        return field;
    }
    // Touchpads send fractions of a line: keep the rest for the next event.
    let id = field.id.with("wheel");
    let steps = ui.data_mut(|d| {
        let rest = d.get_temp_mut_or(id, 0.0_f32);
        *rest += lines;
        let whole = rest.trunc();
        *rest -= whole;
        whole
    });
    let new =
        (value.to_f64() + f64::from(steps)).clamp(range.start().to_f64(), range.end().to_f64());
    if steps != 0.0 && new != value.to_f64() {
        *value = T::from_f64(new);
        field.mark_changed();
    }
    field
}

/// Width and height fields; `ratio` keeps w / h.
fn size_fields(ui: &mut egui::Ui, w: &mut usize, h: &mut usize, ratio: Option<f32>) {
    egui::Grid::new("size")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            ui.label("Width");
            let field = ui.add(egui::DragValue::new(w).range(1..=16384).suffix(" px"));
            let wc = wheel(ui, field, w, 1..=16384).changed();
            ui.end_row();
            ui.label("Height");
            let field = ui.add(egui::DragValue::new(h).range(1..=16384).suffix(" px"));
            let hc = wheel(ui, field, h, 1..=16384).changed();
            ui.end_row();
            if let Some(r) = ratio {
                if wc {
                    *h = ((*w as f32 / r).round() as usize).clamp(1, 16384);
                } else if hc {
                    *w = ((*h as f32 * r).round() as usize).clamp(1, 16384);
                }
            }
        });
}

/// The settings window; returns whether it stays open. Changes apply and save at once.
fn settings_modal(ctx: &egui::Context, settings: &mut Settings, updates: &Updates) -> bool {
    widgets::settings_modal(ctx, |ui| {
        egui::Grid::new("settings_grid")
            .num_columns(2)
            .spacing([20.0, 12.0])
            .show(ui, |ui| {
                ui.label("Theme");
                ui.horizontal(|ui| {
                    for choice in ThemeChoice::ALL {
                        let on = settings.theme.choice() == choice;
                        if ui.selectable_label(on, choice.label()).clicked() {
                            settings.set_theme(ui.ctx(), choice);
                        }
                    }
                });
                ui.end_row();
                ui.label("Updates");
                if ui
                    .checkbox(&mut settings.check_updates, "Check for update on start")
                    .changed()
                {
                    settings.save();
                    if settings.check_updates {
                        updates.check(ui.ctx());
                    }
                }
                ui.end_row();
            });
    })
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        if let Some(wayland) = &mut self.wayland {
            wayland.stop();
        }
        self.updates.restart_on_exit(self.doc.path.iter());
        mi_kit::window::save("mi-painter", &self.window);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.input(|i| self.window.update(i));
        self.finished_jobs();
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.guard(After::Quit);
        }
        // Files dropped on the window, on X11 (on Wayland they come as `Done::Dropped`).
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_paths(dropped);
        }

        let modal = self.modal_open();
        let mut commands = Vec::new();
        let menu = egui::Panel::top("menu")
            .show(ui, |ui| self.menu_bar(ui))
            .inner;
        let toolbar = egui::Panel::top("toolbar")
            .show(ui, |ui| self.toolbar(ui))
            .inner;
        let strip = egui::Panel::left("tools")
            .resizable(false)
            .exact_size(48.0)
            .show(ui, |ui| {
                ui.vertical_centered(|ui| self.tool_strip(ui)).inner
            })
            .inner;
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::bottom("palette").show(ui, |ui| self.palette(ui));
        if !modal {
            commands.extend(menu.or(toolbar).or(strip));
            let typing = ctx.memory(|m| m.focused().is_some());
            // Text on the picture takes the keys a field would.
            let text_box = !typing && self.doc.typing();
            let mut typed = String::new();
            let mut done_typing = false;
            ctx.input_mut(|i| {
                for (mods, key, c) in SHORTCUTS {
                    if text_box && mods == Modifiers::NONE {
                        continue;
                    }
                    if i.consume_shortcut(&KeyboardShortcut::new(mods, key)) {
                        commands.push(c);
                    }
                }
                if text_box {
                    for e in &i.events {
                        match e {
                            egui::Event::Text(t) | egui::Event::Paste(t) => typed.push_str(t),
                            egui::Event::Key {
                                key: Key::Enter,
                                pressed: true,
                                ..
                            } => typed.push('\n'),
                            egui::Event::Key {
                                key: Key::Backspace,
                                pressed: true,
                                ..
                            } => typed.push('\u{8}'),
                            _ => {}
                        }
                    }
                    done_typing = i.consume_key(Modifiers::NONE, Key::Escape);
                } else if !typing {
                    for (key, c) in KEYS {
                        if i.consume_key(Modifiers::NONE, key) {
                            commands.push(c);
                        }
                    }
                    if i.consume_key(Modifiers::NONE, Key::Escape) {
                        commands.push(Command::Deselect);
                    }
                }
            });
            // Clipboard keys come as events; what Paste as New Picture asked for comes the
            // frame after (as text, or nothing, when there's no image).
            let paste_new = std::mem::take(&mut self.paste_new);
            let mut pasted = None;
            for event in ctx.input(|i| i.events.clone()) {
                match event {
                    egui::Event::Copy => commands.push(Command::Copy),
                    egui::Event::Cut => commands.push(Command::Cut),
                    egui::Event::PasteImage(image) => pasted = Some(image),
                    _ => {}
                }
            }
            if let Some(image) = pasted {
                let pic = Picture::from_color_image(&image);
                match paste_new {
                    true => self.guard(After::PasteNew(pic)),
                    false => self.paste(pic),
                }
            }
            if done_typing {
                self.doc.commit();
            }
            for c in commands {
                self.run(&ctx, c);
            }
            let i = usize::from(self.button == PointerButton::Secondary);
            let style = text::TextStyle {
                size: self.opts.size,
                smooth: self.opts.smooth,
                color: self.colors[i],
            };
            self.doc.type_text(&typed, style);
        }

        let changed = self.doc.take_changed();
        let mods = ui.input(|i| i.modifiers);
        let on_handle = self.canvas.hover.is_some_and(|p| self.on_handle(p));
        let overlay = Overlay {
            selection: self.doc.outline(),
            dragged: self.doc.dragged(),
            handle: self.handle(),
            brush: matches!(self.tool, Tool::Brush | Tool::Eraser).then_some(self.opts.size),
            text: self.doc.text_box(),
            grid: self.grid,
            cursor: match self.tool {
                Tool::Select if on_handle && mods.shift => egui::CursorIcon::ResizeNwSe,
                Tool::Select if on_handle && mods.alt => egui::CursorIcon::ResizeHorizontal,
                Tool::Select if on_handle => egui::CursorIcon::Move,
                Tool::Select
                    if !(mods.shift || mods.alt)
                        && self.canvas.hover.is_some_and(|p| self.doc.in_selection(p)) =>
                {
                    egui::CursorIcon::Move
                }
                Tool::Text if on_handle => egui::CursorIcon::Move,
                Tool::Text => egui::CursorIcon::Text,
                _ => egui::CursorIcon::Crosshair,
            },
        };
        let inputs = egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.canvas.show(ui, &self.doc.pic, changed, &overlay)
            })
            .inner;
        // A drag that started before a dialog opened still ends.
        if !modal || inputs.iter().any(|i| matches!(i, Input::Release(_))) {
            self.canvas_input(inputs);
        }
        self.dialogs(&ctx);

        let dot = if self.doc.is_dirty() { "● " } else { "" };
        let title = format!("{dot}{} – mi-painter", self.title());
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Pos2, pos2, vec2};

    fn app() -> App {
        let ctx = egui::Context::default();
        // Built directly: `Settings::load` would read the real config file.
        let settings = Settings {
            theme: Arc::new(mi_kit::theme::Theme::new(ThemeChoice::System)),
            check_updates: false,
        };
        // Never checks for updates: tests stay off the network.
        let updates = Updates::new("mi-painter", "0.0.0");
        App::new(ctx, settings, updates)
    }

    /// Runs the whole app headless, one frame per event list.
    struct Frames {
        time: f64,
    }

    impl Frames {
        fn run(&mut self, app: &mut App, events: Vec<Event>) {
            self.time += 0.05;
            let input = egui::RawInput {
                events,
                time: Some(self.time),
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0))),
                ..Default::default()
            };
            let mut frame = eframe::Frame::_new_kittest();
            let ctx = app.ctx.clone();
            let mut out = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
            out.textures_delta.clear();
        }

        /// Presses `button` at picture pixel `from`, drags to `to` and lets go.
        fn drag(&mut self, app: &mut App, button: PointerButton, from: Pos2, to: Pos2) {
            let (a, b) = (app.canvas.screen_of(from), app.canvas.screen_of(to));
            let press = |pos, pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.run(app, vec![Event::PointerMoved(a)]);
            self.run(app, vec![press(a, true)]);
            self.run(app, vec![Event::PointerMoved(a.lerp(b, 0.5))]);
            self.run(app, vec![Event::PointerMoved(b)]);
            self.run(app, vec![press(b, false)]);
        }
    }

    #[test]
    fn the_mouse_paints_under_the_pointer_at_any_zoom() {
        let mut app = app();
        app.open_doc(Picture::new(200, 100, WHITE), None);
        app.colors = [[0, 0, 0, 255], [255, 0, 0, 255]];
        let mut f = Frames { time: 0.0 };
        f.run(&mut app, vec![]);
        f.run(&mut app, vec![]);
        f.drag(
            &mut app,
            PointerButton::Primary,
            pos2(20.5, 20.5),
            pos2(180.5, 20.5),
        );
        assert_eq!(app.doc.pic.get(100, 20), [0, 0, 0, 255]);
        assert_eq!(app.doc.pic.get(100, 40), WHITE);
        // Zoomed in, the right button paints in the secondary colour.
        app.run(&app.ctx.clone(), Command::ZoomIn);
        app.run(&app.ctx.clone(), Command::ZoomIn);
        f.run(&mut app, vec![]);
        f.run(&mut app, vec![]);
        assert!(app.canvas.zoom > 1.0);
        f.drag(
            &mut app,
            PointerButton::Secondary,
            pos2(95.5, 60.5),
            pos2(105.5, 60.5),
        );
        assert_eq!(app.doc.pic.get(100, 60), [255, 0, 0, 255]);
        assert_eq!(app.doc.pic.get(100, 70), WHITE);
        app.doc.undo();
        app.doc.undo();
        assert!(!app.doc.is_dirty());
    }

    #[test]
    fn saving_writes_the_file_and_clears_the_unsaved_mark() {
        let mut app = app();
        let dir = std::env::temp_dir().join(format!("mi-painter-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        app.open_doc(Picture::new(30, 20, CLEAR), None);
        app.doc.replace(Picture::new(30, 20, [9, 8, 7, 255]));
        assert!(app.doc.is_dirty());
        // Quitting asks first; "Don't Save" closes.
        app.guard(After::Quit);
        assert!(matches!(app.dialog, Some(Dialog::Unsaved(After::Quit))));
        let dialog = app.dialog.take().unwrap();
        app.answered(dialog, Answer::Cancel);
        assert!(!app.quitting);

        app.save_to(path.clone());
        for _ in 0..500 {
            app.finished_jobs();
            if !app.doc.is_dirty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!app.doc.is_dirty());
        assert_eq!(app.doc.path.as_deref(), Some(path.as_path()));
        assert_eq!(
            files::load(&path).unwrap(),
            Picture::new(30, 20, [9, 8, 7, 255])
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_wheel_steps_a_number_field_within_its_range() {
        let ctx = egui::Context::default();
        let mut value = 5_usize;
        let mut time = 0.0;
        let mut frame = |events: Vec<Event>, value: &mut usize| {
            time += 0.05;
            let input = egui::RawInput {
                events,
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(300.0, 100.0))),
                ..Default::default()
            };
            let mut field = None;
            let mut out = ctx.run_ui(input, |ui| {
                let r = ui.add(egui::DragValue::new(value).range(1..=6));
                field = Some(wheel(ui, r, value, 1..=6));
            });
            out.textures_delta.clear();
            field.unwrap()
        };
        let notch = |y: f32, unit| Event::MouseWheel {
            unit,
            delta: vec2(0.0, y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        };
        let at = frame(vec![], &mut value).rect.center();
        assert!(!frame(vec![notch(1.0, egui::MouseWheelUnit::Line)], &mut value).changed());
        assert_eq!(value, 5, "not hovered: nothing");
        frame(vec![Event::PointerMoved(at)], &mut value);
        frame(vec![notch(1.0, egui::MouseWheelUnit::Line)], &mut value);
        assert_eq!(value, 6, "up for more");
        assert!(!frame(vec![notch(1.0, egui::MouseWheelUnit::Line)], &mut value).changed());
        assert_eq!(value, 6, "kept in range");
        frame(vec![notch(-2.0, egui::MouseWheelUnit::Line)], &mut value);
        assert_eq!(value, 4, "down for less, a step per notch");
        let speed = ctx.options(|o| o.input_options.line_scroll_speed);
        frame(
            vec![notch(-0.6 * speed, egui::MouseWheelUnit::Point)],
            &mut value,
        );
        assert_eq!(value, 4, "part of a line: not yet");
        frame(
            vec![notch(-0.6 * speed, egui::MouseWheelUnit::Point)],
            &mut value,
        );
        assert_eq!(value, 3, "the parts add up");
    }

    #[test]
    fn hex_colours_in_the_usual_forms() {
        assert_eq!(parse_hex("#FF8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_hex(" ff8000 "), Some([255, 128, 0, 255]));
        assert_eq!(parse_hex("#f80"), Some([255, 136, 0, 255]));
        assert_eq!(parse_hex("#FF800080"), Some([255, 128, 0, 128]));
        for bad in ["", "#12", "#12345", "#GG0000", "#ÿÿÿ"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
        for c in [[255, 128, 0, 255], [1, 2, 3, 4]] {
            assert_eq!(parse_hex(&to_hex(c)), Some(c));
        }
    }

    #[test]
    fn typing_on_the_picture_takes_the_tool_keys_until_esc() {
        let mut app = app();
        app.open_doc(Picture::new(200, 100, WHITE), None);
        let mut f = Frames { time: 0.0 };
        f.run(&mut app, vec![]);
        f.run(&mut app, vec![]);
        app.set_tool(Tool::Text);
        assert_eq!(app.opts.size, 24.0, "text starts bigger");
        let at = Pos2::new(10.0, 10.0);
        f.drag(&mut app, PointerButton::Primary, at, at);
        assert!(app.doc.typing());
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        f.run(&mut app, vec![key(Key::B), Event::Text("b".into())]);
        assert_eq!(app.tool, Tool::Text, "B typed, not the brush");
        assert!(app.doc.is_dirty(), "the letter is on the picture");
        let top_left = app.doc.text_box().unwrap().0.0;
        let h = app.handle().unwrap();
        f.drag(
            &mut app,
            PointerButton::Primary,
            h,
            h + egui::vec2(30.0, 20.0),
        );
        assert!(app.doc.typing(), "the handle moves the text, not a new one");
        let moved = app.doc.text_box().unwrap().0.0;
        assert_eq!(moved - top_left, egui::vec2(30.0, 20.0));
        f.run(&mut app, vec![key(Key::Escape)]);
        assert!(!app.doc.typing(), "Esc: done");
        f.run(&mut app, vec![key(Key::B)]);
        assert_eq!(app.tool, Tool::Brush, "the keys are tools again");
        app.doc.undo();
        assert!(!app.doc.is_dirty());
    }

    #[test]
    fn each_tool_keeps_its_own_size() {
        let mut app = app();
        app.set_tool(Tool::Brush);
        app.opts.size = 30.0;
        app.set_tool(Tool::Line);
        assert_eq!(app.opts.size, 4.0, "the line's own size");
        app.run(&app.ctx.clone(), Command::Bigger);
        app.set_tool(Tool::Select);
        app.set_tool(Tool::Brush);
        assert_eq!(app.opts.size, 30.0, "the brush's size came back");
        app.set_tool(Tool::Line);
        assert_eq!(app.opts.size, 5.0, "so did the line's");
    }

    #[test]
    fn rotating_from_the_dialog_is_one_undo_step() {
        let mut app = app();
        app.open_doc(Picture::new(30, 10, WHITE), None);
        app.run(&app.ctx.clone(), Command::Rotate);
        let Some(Dialog::Rotate { thumb, .. }) = &app.dialog else {
            panic!("the dialog")
        };
        assert_eq!(
            (thumb.w, thumb.h),
            (30, 10),
            "small pictures preview as they are"
        );
        let dialog = app.dialog.take().unwrap();
        app.answered(dialog, Answer::Ok);
        assert_eq!((app.doc.pic.w, app.doc.pic.h), (10, 30), "90° by default");
        app.doc.undo();
        assert_eq!((app.doc.pic.w, app.doc.pic.h), (30, 10));
    }

    #[test]
    fn paste_as_new_picture_takes_the_next_pasted_image_only() {
        let mut app = app();
        app.open_doc(Picture::new(10, 10, WHITE), None);
        let mut f = Frames { time: 0.0 };
        let image = |w, h| {
            Event::PasteImage(Arc::new(egui::ColorImage::filled(
                [w, h],
                egui::Color32::RED,
            )))
        };
        let ctrl_alt_v = Event::Key {
            key: Key::V,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL | Modifiers::ALT | Modifiers::COMMAND,
        };
        // The key asks for the clipboard; its image comes the frame after.
        f.run(&mut app, vec![ctrl_alt_v]);
        f.run(&mut app, vec![image(30, 20)]);
        assert_eq!((app.doc.pic.w, app.doc.pic.h), (30, 20));
        assert!(!app.doc.is_dirty() && app.doc.path.is_none());

        // Unsaved changes: asked first.
        app.doc.replace(Picture::new(5, 5, WHITE));
        app.run(&app.ctx.clone(), Command::PasteNew);
        f.run(&mut app, vec![image(8, 8)]);
        assert!(matches!(
            app.dialog,
            Some(Dialog::Unsaved(After::PasteNew(_)))
        ));
        app.dialog = None;

        // Text on the clipboard: nothing, and the next plain paste goes into the picture.
        app.run(&app.ctx.clone(), Command::PasteNew);
        f.run(&mut app, vec![Event::Paste("text".into())]);
        f.run(&mut app, vec![image(2, 2)]);
        assert_eq!((app.doc.pic.w, app.doc.pic.h), (5, 5));
        assert_eq!(app.doc.selection(), Some((0, 0, 2, 2)));
    }

    #[test]
    fn opening_and_saving_go_into_open_recent_and_gone_files_drop_out() {
        let mut app = app();
        app.recent.set_limit(RECENT);
        let send = |app: &App, done| app.jobs.sender().send(done).unwrap();
        let (a, gone) = (
            PathBuf::from("/pictures/a.png"),
            PathBuf::from("/no/such/b.png"),
        );
        send(
            &app,
            Done::Loaded {
                path: a.clone(),
                result: Ok(Picture::new(4, 4, WHITE)),
            },
        );
        app.recent.add(&gone);
        send(
            &app,
            Done::Loaded {
                path: gone.clone(),
                result: Err("not found".into()),
            },
        );
        app.finished_jobs();
        assert_eq!(app.recent.paths(), std::slice::from_ref(&a));
        assert_eq!(app.errors.len(), 1);

        let saved = PathBuf::from("/pictures/c.png");
        send(
            &app,
            Done::Saved {
                path: saved.clone(),
                state: 0,
                result: Ok(()),
            },
        );
        app.finished_jobs();
        assert_eq!(app.recent.paths(), [saved, a]);
    }

    #[test]
    fn a_paste_bigger_than_the_picture_can_grow_the_canvas() {
        let mut app = app();
        app.open_doc(Picture::new(10, 10, WHITE), None);
        app.paste(Picture::new(30, 5, [1, 2, 3, 255]));
        let dialog = app.dialog.take().expect("asks first");
        app.answered(dialog, Answer::Ok);
        assert_eq!((app.doc.pic.w, app.doc.pic.h), (30, 10));
        assert_eq!(app.doc.pic.get(25, 2), [1, 2, 3, 255]);
        assert_eq!(app.doc.selection(), Some((0, 0, 30, 5)));
        assert_eq!(app.tool, Tool::Select);
        app.doc.undo();
        app.doc.undo();
        assert_eq!(app.doc.pic, Picture::new(10, 10, WHITE));
    }
}
