mod compare;
mod doc;
mod editor;
mod files;
mod find;
mod highlight;
mod instance;
mod plot;
mod portal;
mod recent;
mod search;
mod session;
mod settings;
mod wayland;

use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, ViewportCommand};
use mi_kit::theme::{self, ThemeChoice};
use mi_kit::update::Updates;
use mi_kit::widgets::{self, icon};

use doc::{Doc, EditKind, Encoding, LineEnding, Selection};
use files::{Done, Jobs, Pick};
use find::{Action, FindBar};
use settings::{FONT_SIZES, Settings, TAB_WIDTHS};

fn main() -> eframe::Result {
    let paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .filter_map(|p| std::path::absolute(p).ok())
        .collect();
    let socket = instance::socket_path();
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
    if let Some(socket) = &socket
        && instance::hand_over(socket, token.as_deref(), &paths)
    {
        return Ok(());
    }
    if run_in_background() {
        return Ok(());
    }
    let listener = socket.and_then(|s| instance::bind(&s).map(|l| (l, s)));
    let window = session::load_window();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("mi-noter")
        .with_app_id("mi-noter")
        .with_inner_size(window.size.unwrap_or([1000.0, 680.0]))
        .with_min_inner_size([480.0, 320.0])
        .with_maximized(window.maximized);
    // shortcut: an X11 position is used as saved, so a window last on a monitor that's gone
    // opens off screen; check it against the monitors if that turns up.
    if let Some(pos) = window.pos {
        viewport = viewport.with_position(pos);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "mi-noter",
        options,
        Box::new(|cc| {
            let settings = Settings::load();
            theme::small_corners(&cc.egui_ctx);
            theme::solid_scroll_bars(&cc.egui_ctx);
            widgets::add_icons(&cc.egui_ctx);
            // Light/Dark apply now; System waits for the portal below (egui's default meanwhile).
            settings.theme.apply(&cc.egui_ctx);
            theme::follow_system(&cc.egui_ctx, Arc::clone(&settings.theme));
            // Ctrl+plus/minus zoom the text, not the whole window.
            cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
            let updates = Updates::new("mi-noter", env!("CARGO_PKG_VERSION"));
            if settings.check_updates {
                updates.check(&cc.egui_ctx);
            }
            let recent = recent::Recent::load(settings.recent_files);
            let mut app = App::new(
                cc.egui_ctx.clone(),
                settings,
                updates,
                recent,
                session::load(),
                paths,
            );
            app.window = window;
            app.keep_paths = session::keep_paths();
            app.wayland = wayland::start(cc, app.jobs.sender());
            app.instance = listener.map(|(listener, socket)| {
                instance::serve(listener, socket, app.jobs.sender(), cc.egui_ctx.clone())
            });
            Ok(Box::new(app))
        }),
    )
}

/// Started from a terminal: starts again in the background, detached from the terminal, so
/// the terminal is free at once. True when that worked and this process should end. Debug
/// builds stay in the foreground, with their output in the terminal.
fn run_in_background() -> bool {
    use std::io::IsTerminal;
    use std::os::unix::process::CommandExt;
    if cfg!(debug_assertions) || !std::io::stdin().is_terminal() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut command = std::process::Command::new(exe);
    command
        .args(std::env::args_os().skip(1))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Safety: setsid is async-signal-safe. A session of its own: closing the terminal
    // doesn't take mi-noter with it.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
    command.spawn().is_ok()
}

#[derive(Clone, Copy, PartialEq)]
enum Command {
    New,
    Open,
    Save,
    SaveAs,
    Close,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    Replace,
    FindNext,
    FindPrevious,
    GoToLine,
    NextTab,
    PreviousTab,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    FindInFiles,
    /// Open the file at this place in the recent list.
    OpenRecent(usize),
    ClearRecent,
    /// Turn following the end of the file on or off, for this tab.
    Tail,
    /// Turn View > Word Wrap on or off, for all tabs.
    WordWrap,
    /// Turn View > Show Whitespace on or off, for all tabs.
    Whitespace,
    /// Tools > Plot Data: chart the active tab's data.
    Plot,
    /// Tools > Compare With: start (or stop) picking the tab to compare the active one with.
    Compare,
    /// Save with these line endings from now on.
    LineEndings(LineEnding),
    /// Save in this encoding from now on.
    Encoding(Encoding),
    /// Fold one level more, from the deepest blocks.
    FoldLevel,
    /// Open one level, from the outermost folds.
    UnfoldLevel,
    FoldAll,
    UnfoldAll,
}

const CMD: Modifiers = Modifiers::COMMAND;
const CMD_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);
const CMD_ALT: Modifiers = Modifiers::COMMAND.plus(Modifiers::ALT);
const ALT_SHIFT: Modifiers = Modifiers::ALT.plus(Modifiers::SHIFT);

/// Checked in order, and a pattern without Shift also matches with Shift held, so the Shift
/// variants come first. Undo, clipboard and Select All are keys of the editor itself.
const SHORTCUTS: [(Modifiers, Key, Command); 28] = [
    // GNOME keeps Ctrl+Alt+arrows for switching workspaces (in a setting its Settings app
    // doesn't show), so collapsing has Alt+Shift+arrows too.
    (ALT_SHIFT, Key::ArrowLeft, Command::FoldLevel),
    (ALT_SHIFT, Key::ArrowRight, Command::UnfoldLevel),
    (ALT_SHIFT, Key::ArrowUp, Command::FoldAll),
    (ALT_SHIFT, Key::ArrowDown, Command::UnfoldAll),
    (CMD_ALT, Key::ArrowLeft, Command::FoldLevel),
    (CMD_ALT, Key::ArrowRight, Command::UnfoldLevel),
    (CMD_ALT, Key::ArrowUp, Command::FoldAll),
    (CMD_ALT, Key::ArrowDown, Command::UnfoldAll),
    (CMD_SHIFT, Key::S, Command::SaveAs),
    (CMD_SHIFT, Key::F, Command::FindInFiles),
    (CMD_SHIFT, Key::Tab, Command::PreviousTab),
    (Modifiers::SHIFT, Key::F3, Command::FindPrevious),
    (CMD, Key::N, Command::New),
    (CMD, Key::O, Command::Open),
    (CMD, Key::S, Command::Save),
    (CMD, Key::W, Command::Close),
    (CMD, Key::Q, Command::Quit),
    (CMD, Key::F, Command::Find),
    (CMD, Key::H, Command::Replace),
    (CMD, Key::G, Command::GoToLine),
    (Modifiers::NONE, Key::F3, Command::FindNext),
    (CMD, Key::Tab, Command::NextTab),
    (CMD, Key::PageDown, Command::NextTab),
    (CMD, Key::PageUp, Command::PreviousTab),
    (CMD, Key::Plus, Command::ZoomIn),
    (CMD, Key::Equals, Command::ZoomIn),
    (CMD, Key::Minus, Command::ZoomOut),
    (CMD, Key::Num0, Command::ZoomReset),
];

struct Tab {
    id: u64,
    doc: Doc,
    view: editor::View,
    /// Numbers "Untitled N" until it has a file.
    untitled: usize,
    /// Saving, or waiting for a Save As dialog.
    busy: bool,
    /// Its file changed on disk while there are unsaved changes, or is gone: a bar above the
    /// text asks what to do.
    disk_notice: Option<DiskNotice>,
    /// Following the end of the file as it grows, like `tail -f`.
    tail: bool,
    /// A tab of charts instead of text; its document stays empty and read-only.
    plot: Option<plot::PlotTab>,
    /// A tab comparing two others, the same way.
    compare: Option<compare::CompareTab>,
    /// The backup of its unsaved text, once written.
    kept: Option<Kept>,
}

/// A backup and the text it holds.
struct Kept {
    file: PathBuf,
    key: DocKey,
}

/// Changes with the text (every edit, undo and reload), the line ending and the encoding.
type DocKey = (u64, LineEnding, Encoding);

fn doc_key(doc: &Doc) -> DocKey {
    (doc.version, doc.eol, doc.encoding)
}

/// The backups a snapshot writes, by tab id, to note on their tabs once it's done.
type Written = Vec<(u64, Kept)>;

/// Unsaved work is kept this many seconds after the last change (another change waits again).
const KEEP_AFTER: f64 = 5.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum DiskNotice {
    Changed(files::Stamp),
    Gone,
}

/// The answers of the bar about a file changed on disk.
enum DiskAnswer {
    Reload,
    Keep,
    Close,
}

impl Tab {
    /// Not a plot or compare tab.
    fn is_text(&self) -> bool {
        self.plot.is_none() && self.compare.is_none()
    }

    fn title(&self) -> String {
        if let Some(plot) = &self.plot {
            return plot.name.clone();
        }
        if let Some(compare) = &self.compare {
            return compare.name.clone();
        }
        match &self.doc.path {
            Some(path) => path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
            None => format!("Untitled {}", self.untitled),
        }
    }
}

/// A file of the last session being opened.
struct Restoring {
    path: PathBuf,
    backup: Option<session::Backup>,
    active: bool,
}

/// Puts a backup's unsaved text into `doc` as one edit, so undo goes back to the file as it
/// is on disk, and its line ending and encoding.
// shortcut: read on the UI thread at start; move to a job if huge unsaved files stall it.
fn apply_backup(doc: &mut Doc, backup: &session::Backup) -> std::io::Result<()> {
    let text = std::fs::read_to_string(&backup.file)?;
    if doc.rope != text.as_str() {
        let all = 0..doc.len_chars();
        doc.replace(all, &text, EditKind::Other);
        doc.break_undo_group();
        doc.select(Selection::cursor(0));
    }
    backup.eol.apply(doc);
    backup.encoding.apply(doc);
    Ok(())
}

/// One editor widget id for all tabs, so the keyboard focus stays on it when switching tabs.
fn editor_id() -> egui::Id {
    egui::Id::unique("editor")
}

/// A path for a menu: the home folder shortened to `~`.
fn menu_path(path: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The empty space behind the tabs.
fn tab_bar_id() -> egui::Id {
    egui::Id::unique("tab_bar")
}

/// Selects `cols` (chars) of `line` (0-based), clamped to the text as it is now.
fn select_at(tab: &mut Tab, line: usize, cols: Range<usize>) {
    let rope = &tab.doc.rope;
    let line = line.min(rope.len_lines() - 1);
    let start = rope.line_to_char(line);
    let text = rope.line(line);
    let len = text.len_chars() - usize::from(text.chars().last() == Some('\n'));
    tab.doc.select(Selection {
        anchor: start + cols.start.min(len),
        head: start + cols.end.min(len),
    });
    tab.doc.break_undo_group();
    tab.view.reveal();
}

/// The cursor to the end of the text, scrolled into view.
fn to_end(tab: &mut Tab) {
    tab.doc.select(Selection::cursor(tab.doc.len_chars()));
    tab.doc.break_undo_group();
    tab.view.reveal();
}

/// The bar above the text when its file changed on disk (with unsaved changes here) or is
/// gone; returns the answer, if clicked.
fn disk_bar(ui: &mut egui::Ui, notice: DiskNotice) -> Option<DiskAnswer> {
    let mut answer = None;
    egui::Frame::NONE
        .fill(ui.visuals().faint_bg_color)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let warn = ui.visuals().warn_fg_color;
                match notice {
                    DiskNotice::Changed(_) => {
                        ui.colored_label(warn, "⚠ This file was changed by another program.");
                        let reload = ui
                            .button("Reload")
                            .on_hover_text("Take the new version; Ctrl+Z brings your changes back");
                        if reload.clicked() {
                            answer = Some(DiskAnswer::Reload);
                        }
                        let keep = ui
                            .button("Keep mine")
                            .on_hover_text("Saving will overwrite the other version");
                        if keep.clicked() {
                            answer = Some(DiskAnswer::Keep);
                        }
                    }
                    DiskNotice::Gone => {
                        ui.colored_label(warn, "⚠ This file was deleted or moved.");
                        if ui.button("Close").clicked() {
                            answer = Some(DiskAnswer::Close);
                        }
                        let keep = ui
                            .button("Keep")
                            .on_hover_text("Keep it open as unsaved; Save writes it back");
                        if keep.clicked() {
                            answer = Some(DiskAnswer::Keep);
                        }
                    }
                }
            });
        });
    answer
}

/// The close ✕ of the tab with this id.
fn tab_close_id(tab: u64) -> egui::Id {
    egui::Id::unique(("tab_close", tab))
}

/// A tab: its title and its close ✕ in one box, so the ✕ clearly belongs to it. Returns the
/// tab and the ✕.
fn tab_button(
    ui: &mut egui::Ui,
    tab: u64,
    title: &str,
    selected: bool,
) -> (egui::Response, egui::Response) {
    use egui::{Rect, Sense, Stroke, StrokeKind, pos2, vec2};
    let pad = ui.spacing().button_padding;
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(title.to_owned(), font, egui::Color32::PLACEHOLDER);
    let x_size = galley.size().y;
    let size = vec2(
        pad.x + galley.size().x + pad.x + x_size + pad.x * 0.5,
        ui.spacing()
            .interact_size
            .y
            .max(galley.size().y + 2.0 * pad.y),
    );
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let tab_response = ui.interact(rect, egui::Id::unique(("tab", tab)), Sense::click());
    // Registered after the tab, so it's on top and takes the clicks on the ✕.
    let x_rect = Rect::from_center_size(
        pos2(rect.right() - pad.x * 0.5 - x_size / 2.0, rect.center().y),
        vec2(x_size, x_size),
    );
    let close = ui.interact(x_rect, tab_close_id(tab), Sense::click());

    let visuals = if close.hovered() {
        ui.style().interact_selectable(&close, selected)
    } else {
        ui.style().interact_selectable(&tab_response, selected)
    };
    let painter = ui.painter();
    // Every tab is a box (button grey, the selection colour when selected), so it's clear
    // which ✕ belongs to which title.
    painter.rect(
        rect,
        visuals.corner_radius,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        StrokeKind::Inside,
    );
    let text_pos = pos2(rect.left() + pad.x, rect.center().y - galley.size().y / 2.0);
    painter.galley(text_pos, galley, visuals.text_color());
    if close.hovered() {
        let fill = ui.visuals().widgets.hovered.bg_fill;
        painter.rect_filled(x_rect, visuals.corner_radius, fill);
    }
    let x = x_rect.shrink(x_size * 0.3);
    let stroke = Stroke::new(1.2, visuals.text_color());
    painter.line_segment([x.left_top(), x.right_bottom()], stroke);
    painter.line_segment([x.right_top(), x.left_bottom()], stroke);
    (tab_response, close)
}

/// A button that stays pressed while `on` (Word Wrap, Tail, Match case…): filled in the hover
/// colour, quieter than egui's selection blue, which marks the chosen one of several.
fn toggle_button<'a>(ui: &egui::Ui, on: bool, atoms: impl egui::IntoAtoms<'a>) -> egui::Button<'a> {
    let button = egui::Button::new(atoms)
        .frame_when_inactive(on)
        .selected(on);
    if on {
        button.fill(ui.visuals().widgets.hovered.weak_bg_fill)
    } else {
        button
    }
}

/// A status bar item whose menu opens upwards with `options` (label, whether it's the current
/// one); the one chosen.
fn status_menu(
    ui: &mut egui::Ui,
    text: String,
    hint: String,
    enabled: bool,
    options: &[(String, bool)],
) -> Option<usize> {
    let button = egui::Button::new(text).frame_when_inactive(false);
    let response = ui.add_enabled(enabled, button).on_hover_text(hint);
    let mut chosen = None;
    // Right-aligned above it: the status bar is at the window's bottom.
    egui::Popup::menu(&response)
        .align(egui::RectAlign::TOP_END)
        .show(|ui| {
            for (i, (label, current)) in options.iter().enumerate() {
                if ui.add(egui::Button::selectable(*current, label)).clicked() {
                    chosen = Some(i);
                }
            }
        });
    chosen
}

/// The text size zoom stays within, in points.
const MIN_FONT: f32 = 6.0;
const MAX_FONT: f32 = 72.0;

struct App {
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    untitled: usize,
    jobs: Jobs,
    settings: Settings,
    settings_open: bool,
    updates: Updates,
    recent: recent::Recent,
    /// Files to open again when restarting into an update.
    reopen: Vec<PathBuf>,
    /// Ctrl+wheel and Ctrl+plus/minus; reset by Ctrl+0, not saved.
    zoom: f32,
    find: FindBar,
    find_in_files: search::FindInFiles,
    /// A Find in Files result being opened: select it once its file has loaded.
    pending_select: Option<(PathBuf, usize, Range<usize>)>,
    /// Next or Previous asked for before the search had caught up with the text.
    pending_step: Option<bool>,
    /// The Go to line box, with what's typed in it.
    goto: Option<String>,
    /// Tabs waiting to close, in order; the first may be asking about unsaved changes.
    closing: VecDeque<u64>,
    /// Close the window once `closing` is done.
    quitting: bool,
    /// Everything is saved or discarded: let the window close.
    quit_now: bool,
    /// The tab whose unsaved changes the user is being asked about.
    asking: Option<u64>,
    errors: VecDeque<String>,
    /// No file dialog portal: ask for a path in the app instead.
    path_box: Option<(Pick, String)>,
    /// Files being read.
    loading: usize,
    /// Files named on the command line: open an empty document if they don't exist yet.
    create_missing: HashSet<PathBuf>,
    /// Files being opened from Find in Files results or restored from the last session: they
    /// don't go into Open Recent.
    skip_recent: HashSet<PathBuf>,
    /// The last session's tabs still to open (and whether each was the active one), one after
    /// another so the tabs keep their order.
    restore: VecDeque<(session::SessionTab, bool)>,
    /// The session file being opened now (a missing one is skipped quietly).
    restoring: Option<Restoring>,
    /// The tab to make active once the session is restored.
    restore_active: Option<u64>,
    /// Files from the command line, opened once the session is back: after its tabs, and
    /// active.
    after_restore: Vec<PathBuf>,
    /// The session to save on exit, taken when quitting started (the quit may close the tabs
    /// one by one).
    quit_session: Option<session::Session>,
    /// Dropped files and coming to the front, on Wayland.
    wayland: Option<wayland::Wayland>,
    /// Taking the files of later launches.
    instance: Option<instance::Server>,
    window_title: String,
    /// The window's size and place, saved on exit.
    window: session::Window,
    /// The Plot Data dialog.
    plot_dialog: Option<plot::Dialog>,
    /// Plot tabs made so far, for their names.
    plots: usize,
    /// Picking the tab to compare this one with (Tools > Compare With).
    comparing: Option<u64>,
    /// Writes the backups of unsaved text and the session file.
    keeper: session::Keeper,
    /// Where they go; None keeps nothing (tests, or no home folder), and quitting asks.
    keep_paths: Option<session::KeepPaths>,
    /// What the session looked like at the last frame (`keep_key`), and when to write it.
    keep_key: u64,
    keep_due: Option<f64>,
    /// The snapshot being written: its answer, and the backups to note once it's done.
    keeping: Option<(Receiver<std::io::Result<()>>, Written)>,
    /// The last snapshot failed (said once, until one works again).
    keep_failed: bool,
    /// Everything was kept when the window was asked to close.
    quit_kept: bool,
}

impl App {
    fn new(
        ctx: egui::Context,
        settings: Settings,
        updates: Updates,
        recent: recent::Recent,
        session: session::Session,
        paths: Vec<PathBuf>,
    ) -> Self {
        let mut app = Self {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            untitled: 0,
            keeper: session::Keeper::new(ctx.clone()),
            jobs: Jobs::new(ctx),
            settings,
            settings_open: false,
            updates,
            recent,
            reopen: Vec::new(),
            zoom: 1.0,
            find: FindBar::default(),
            find_in_files: search::FindInFiles::default(),
            pending_select: None,
            pending_step: None,
            goto: None,
            closing: VecDeque::new(),
            quitting: false,
            quit_now: false,
            asking: None,
            errors: VecDeque::new(),
            path_box: None,
            loading: 0,
            create_missing: HashSet::new(),
            skip_recent: HashSet::new(),
            restore: VecDeque::new(),
            restoring: None,
            restore_active: None,
            after_restore: Vec::new(),
            quit_session: None,
            wayland: None,
            instance: None,
            window_title: String::new(),
            window: session::Window::default(),
            plot_dialog: None,
            plots: 0,
            comparing: None,
            keep_paths: None,
            keep_key: 0,
            keep_due: None,
            keeping: None,
            keep_failed: false,
            quit_kept: false,
        };
        app.add_tab(Doc::new(None), 0);
        // The files open when mi-noter last quit, then any from the command line ("Open with"):
        // there's one window for all launches.
        let active = session.active;
        app.restore = (session.tabs.into_iter().enumerate())
            .map(|(i, tab)| (tab, Some(i) == active))
            .collect();
        app.after_restore = paths;
        app.next_restore();
        app
    }

    /// Opens the next tab of the last session, or, when they're all done, activates the tab
    /// that was active and opens the files from the command line.
    fn next_restore(&mut self) {
        while let Some((tab, active)) = self.restore.pop_front() {
            match (tab.path, tab.backup) {
                (Some(path), backup) => match self.index_of_path(&path) {
                    None => {
                        self.restoring = Some(Restoring {
                            path: path.clone(),
                            backup,
                            active,
                        });
                        self.skip_recent.insert(path.clone());
                        self.open_path(path);
                        return;
                    }
                    Some(i) if active => self.restore_active = Some(self.tabs[i].id),
                    Some(_) => {}
                },
                (None, Some(backup)) => {
                    let mut doc = Doc::new(None);
                    match apply_backup(&mut doc, &backup) {
                        Ok(()) => {
                            let key = doc_key(&doc);
                            self.add_tab(doc, 0);
                            self.tab_mut().kept = Some(Kept {
                                file: backup.file,
                                key,
                            });
                            if active {
                                self.restore_active = Some(self.tab().id);
                            }
                        }
                        Err(e) => self
                            .errors
                            .push_back(format!("Couldn't bring back an unsaved tab:\n{e}")),
                    }
                }
                (None, None) => {}
            }
        }
        if let Some(i) = self.restore_active.take().and_then(|id| self.index(id)) {
            self.active = i;
        }
        for path in std::mem::take(&mut self.after_restore) {
            if self.index_of_path(&path).is_none() {
                self.create_missing.insert(path.clone());
            }
            self.open_path(path);
        }
    }

    fn index_of_path(&self, path: &std::path::Path) -> Option<usize> {
        self.tabs
            .iter()
            .position(|t| t.doc.path.as_deref() == Some(path))
    }

    /// The files open now, for the next start.
    fn session(&self) -> session::Session {
        let mut session = session::Session::default();
        for (i, tab) in self.tabs.iter().enumerate() {
            let Some(path) = &tab.doc.path else { continue };
            if i == self.active {
                session.active = Some(session.tabs.len());
            }
            session.tabs.push(session::SessionTab {
                path: Some(path.clone()),
                backup: None,
            });
        }
        session
    }

    /// The tabs for the next start, unsaved ones included, and the backups to write for them:
    /// only of the tabs that changed since their last one (with the backups to note once
    /// written). Empty untitled tabs and plot tabs are left out.
    fn snapshot(&self, paths: &session::KeepPaths) -> (session::Snapshot, Written) {
        let (mut session, mut writes, mut kept) =
            (session::Session::default(), Vec::new(), Vec::new());
        for (i, tab) in self.tabs.iter().enumerate() {
            let doc = &tab.doc;
            let backup = doc.is_dirty().then(|| {
                let key = doc_key(doc);
                let file = match &tab.kept {
                    Some(k) if k.key == key => k.file.clone(),
                    _ => {
                        let name = format!("{}-{}", std::process::id(), tab.id);
                        let file = paths.backups.join(name);
                        writes.push((file.clone(), doc.rope.clone()));
                        kept.push((
                            tab.id,
                            Kept {
                                file: file.clone(),
                                key,
                            },
                        ));
                        file
                    }
                };
                session::Backup {
                    file,
                    eol: doc.eol,
                    encoding: doc.encoding,
                }
            });
            if doc.path.is_none() && backup.is_none() {
                continue;
            }
            if i == self.active {
                session.active = Some(session.tabs.len());
            }
            session.tabs.push(session::SessionTab {
                path: doc.path.clone(),
                backup,
            });
        }
        let paths = paths.clone();
        (
            session::Snapshot {
                paths,
                writes,
                session,
            },
            kept,
        )
    }

    /// Changes whenever the session would: the tabs, their files, unsaved text and the active
    /// tab.
    fn keep_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        self.active.hash(&mut h);
        for tab in &self.tabs {
            let doc = &tab.doc;
            (tab.id, &doc.path, doc.is_dirty(), doc_key(doc)).hash(&mut h);
        }
        h.finish()
    }

    /// Every frame: notes the backups of a finished snapshot, and writes the next one
    /// `KEEP_AFTER` seconds after the last change, in the background.
    // shortcut: a tab's whole text is written each time; for huge files, write only what
    // changed if that turns out to be slow.
    fn keep(&mut self, ctx: &egui::Context) {
        let Some(paths) = &self.keep_paths else {
            return;
        };
        if let Some((answer, _)) = &self.keeping
            && let Ok(result) = answer.try_recv()
            && let Some((_, kept)) = self.keeping.take()
        {
            match result {
                Ok(()) => {
                    self.keep_failed = false;
                    for (id, k) in kept {
                        if let Some(i) = self.index(id) {
                            self.tabs[i].kept = Some(k);
                        }
                    }
                }
                Err(e) if !self.keep_failed => {
                    self.keep_failed = true;
                    self.errors.push_back(format!(
                        "Couldn't keep the unsaved changes for the next start:\n{e}"
                    ));
                }
                Err(_) => {}
            }
        }
        let now = ctx.input(|i| i.time);
        let key = self.keep_key();
        if key != self.keep_key {
            self.keep_key = key;
            self.keep_due = Some(now + KEEP_AFTER);
        }
        match self.keep_due {
            Some(due) if now >= due && self.keeping.is_none() => {
                self.keep_due = None;
                let (snapshot, kept) = self.snapshot(paths);
                self.keeping = Some((self.keeper.send(snapshot), kept));
            }
            // Still writing the last one: its answer repaints.
            Some(due) if now >= due => {}
            Some(due) => ctx.request_repaint_after(std::time::Duration::from_secs_f64(due - now)),
            None => {}
        }
    }

    /// A restored file has its tab: put back its unsaved text, and note if it was active.
    fn finish_restore(&mut self, restoring: &Restoring) {
        if let Some(backup) = &restoring.backup {
            let tab = self.tab_mut();
            match apply_backup(&mut tab.doc, backup) {
                Ok(()) => {
                    tab.kept = Some(Kept {
                        file: backup.file.clone(),
                        key: doc_key(&tab.doc),
                    })
                }
                Err(e) => {
                    let name = restoring.path.display();
                    self.errors.push_back(format!(
                        "Couldn't bring back the unsaved changes of {name}:\n{e}"
                    ));
                }
            }
        }
        if restoring.active {
            self.restore_active = Some(self.tab().id);
        }
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// The tab that saving and the Edit menu act on: the active one, or in a compare tab,
    /// the side last clicked or typed in.
    fn target(&self) -> usize {
        match &self.tab().compare {
            Some(c) => self.index(c.sides[c.focus]).unwrap_or(self.active),
            None => self.active,
        }
    }

    /// Compares tab `from` (left) with tab `to` (right) in a new tab.
    fn add_compare(&mut self, from: usize, to: usize) {
        let (a, b) = (&self.tabs[from], &self.tabs[to]);
        let name = format!("{} ↔ {}", a.title(), b.title());
        // The two ids after the tab's own keep the sides' scroll positions.
        let panes = [self.next_id + 1, self.next_id + 2];
        let compare = compare::CompareTab::new(name, [a.id, b.id], panes, [&a.doc, &b.doc]);
        let mut doc = Doc::new(None);
        doc.read_only = Some("A comparison".into());
        self.tabs.push(Tab {
            id: self.next_id,
            doc,
            view: editor::View::default(),
            untitled: 0,
            busy: false,
            disk_notice: None,
            tail: false,
            kept: None,
            plot: None,
            compare: Some(compare),
        });
        self.next_id += 3;
        self.active = self.tabs.len() - 1;
    }

    /// Opens `doc` in a new tab, or, for a file or restored text, in place of a fresh empty
    /// "Untitled" one.
    fn add_tab(&mut self, doc: Doc, max_cols: usize) {
        let replace = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.doc.is_pristine() && !t.busy && t.is_text())
            && (doc.path.is_some() || !doc.is_pristine());
        let untitled = match (&doc.path, replace) {
            // Restored text takes the empty tab's number too.
            (None, true) => self.tabs[self.active].untitled,
            (None, false) => {
                self.untitled += 1;
                self.untitled
            }
            (Some(_), _) => {
                // The number of a replaced empty tab is free again if it was the last one.
                if replace && self.tabs[self.active].untitled == self.untitled {
                    self.untitled -= 1;
                }
                0
            }
        };
        let tab = Tab {
            id: self.next_id,
            view: editor::View::new(
                max_cols,
                highlight::Highlight::for_file(doc.path.as_deref(), &doc.rope),
            ),
            doc,
            untitled,
            busy: false,
            disk_notice: None,
            tail: false,
            kept: None,
            plot: None,
            compare: None,
        };
        self.next_id += 1;
        if replace {
            self.tabs[self.active] = tab;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
    }

    /// Opens `path` (or switches to its tab) and selects `cols` (chars) of `line` (0-based).
    fn open_at(&mut self, path: PathBuf, line: usize, cols: Range<usize>) {
        match self
            .tabs
            .iter()
            .position(|t| t.doc.path.as_ref() == Some(&path))
        {
            Some(i) => {
                self.active = i;
                select_at(&mut self.tabs[i], line, cols);
            }
            None => {
                self.pending_select = Some((path.clone(), line, cols));
                self.skip_recent.insert(path.clone());
                self.open_path(path);
            }
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| t.doc.path.as_ref() == Some(&path))
        {
            self.active = i;
            return;
        }
        self.loading += 1;
        self.jobs.load(path);
    }

    fn save(&mut self, id: u64, save_as: bool) {
        let Some(i) = self.index(id) else { return };
        let tab = &mut self.tabs[i];
        // A read-only document shows lossy text; saving it would change the file.
        if tab.busy || tab.doc.read_only.is_some() {
            return;
        }
        tab.busy = true;
        let doc = &tab.doc;
        match &doc.path {
            Some(path) if !save_as => {
                let rope = doc.rope.clone();
                self.jobs
                    .save(id, path.clone(), rope, doc.eol, doc.encoding, doc.state());
            }
            path => {
                let folder = files::dialog_folder(path.as_deref());
                self.jobs.pick(Pick::SaveAs(id), folder, tab.title());
            }
        }
    }

    /// Adds `chart` to the plot tab `target`, or to a new one (plot1, plot2…).
    fn add_chart(&mut self, chart: plot::Chart, target: Option<u64>) {
        if let Some(i) = target.and_then(|id| self.index(id))
            && let Some(plot) = &mut self.tabs[i].plot
        {
            plot.charts.push(chart);
            self.active = i;
            return;
        }
        self.plots += 1;
        let mut doc = Doc::new(None);
        doc.read_only = Some("A plot".into());
        self.tabs.push(Tab {
            id: self.next_id,
            doc,
            view: editor::View::default(),
            untitled: 0,
            busy: false,
            disk_notice: None,
            tail: false,
            kept: None,
            plot: Some(plot::PlotTab {
                name: format!("plot{}", self.plots),
                charts: vec![chart],
                area: egui::Rect::NOTHING,
            }),
            compare: None,
        });
        self.next_id += 1;
        self.active = self.tabs.len() - 1;
    }

    fn close(&mut self, id: u64) {
        if !self.closing.contains(&id) {
            self.closing.push_back(id);
        }
    }

    fn stop_closing(&mut self) {
        self.closing.clear();
        self.quitting = false;
        self.quit_session = None;
        self.updates.cancel_restart();
    }

    fn remove_tab(&mut self, i: usize) {
        self.tabs.remove(i);
        if i < self.active || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        // Always one tab, even while quitting: the window closes right after.
        if self.tabs.is_empty() {
            self.add_tab(Doc::new(None), 0);
        }
    }

    /// Closes the queued tabs that can close; stops at one that is saving or has unsaved
    /// changes (and asks about it).
    fn process_closing(&mut self, ctx: &egui::Context) {
        while let Some(&id) = self.closing.front() {
            let Some(i) = self.index(id) else {
                self.closing.pop_front();
                continue;
            };
            if self.tabs[i].busy {
                return;
            }
            if self.tabs[i].doc.is_dirty() {
                if self.asking.is_none() {
                    self.asking = Some(id);
                    self.active = i;
                }
                return;
            }
            self.remove_tab(i);
            self.closing.pop_front();
        }
        if self.quitting {
            self.quit_now = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// The answer to "Save changes?": save, don't save, or (None) cancel closing.
    fn answer_unsaved(&mut self, id: u64, save: Option<bool>) {
        self.asking = None;
        match save {
            Some(true) => self.save(id, false),
            Some(false) => {
                if let Some(i) = self.index(id) {
                    self.remove_tab(i);
                }
            }
            None => self.stop_closing(),
        }
    }

    /// Another program changed (or removed) the file at `path`. A tab without unsaved changes
    /// takes the new text; one with them, or whose file is gone, asks.
    fn on_disk(&mut self, path: &std::path::Path, stamp: Option<files::Stamp>) {
        let Some(i) = self.index_of_path(path) else {
            return;
        };
        let tab = &mut self.tabs[i];
        // Saving now: the save brings its own stamp.
        if tab.busy || stamp == tab.doc.disk {
            return;
        }
        match stamp {
            Some(stamp) if !tab.doc.is_dirty() => {
                tab.doc.disk = Some(stamp);
                tab.disk_notice = None;
                self.jobs.reload(tab.id, path.to_path_buf());
            }
            Some(stamp) => tab.disk_notice = Some(DiskNotice::Changed(stamp)),
            None => tab.disk_notice = Some(DiskNotice::Gone),
        }
    }

    fn answer_disk_notice(&mut self, i: usize, answer: DiskAnswer) {
        let tab = &mut self.tabs[i];
        let Some(notice) = tab.disk_notice.take() else {
            return;
        };
        match (answer, notice) {
            (DiskAnswer::Reload, DiskNotice::Changed(stamp)) => {
                tab.doc.disk = Some(stamp);
                if let Some(path) = tab.doc.path.clone() {
                    self.jobs.reload(tab.id, path);
                }
            }
            (DiskAnswer::Keep, DiskNotice::Changed(stamp)) => tab.doc.disk = Some(stamp),
            (DiskAnswer::Keep, DiskNotice::Gone) => {
                tab.doc.disk = None;
                // Nothing on disk: Save writes it back.
                tab.doc.mark_unsaved();
            }
            (DiskAnswer::Close, _) => {
                let id = tab.id;
                self.close(id);
            }
            (DiskAnswer::Reload, DiskNotice::Gone) => {}
        }
    }

    fn finished_jobs(&mut self) {
        let open = self
            .tabs
            .iter()
            .filter_map(|t| t.doc.path.clone())
            .collect();
        self.jobs.watch(open);
        let done: Vec<Done> = self.jobs.finished().collect();
        for done in done {
            match done {
                Done::OnDisk { path, stamp } => self.on_disk(&path, stamp),
                Done::Open(paths) => paths.into_iter().for_each(|p| self.open_path(p)),
                Done::Launched { paths, token } => {
                    paths.into_iter().for_each(|p| self.open_path(p));
                    if let Some(wayland) = &self.wayland {
                        wayland.activate(token);
                    }
                }
                Done::Reloaded { tab, result } => {
                    let Some(i) = self.index(tab) else { continue };
                    let tab = &mut self.tabs[i];
                    match result {
                        Ok(loaded) => {
                            tab.doc.reload(loaded);
                            if tab.tail {
                                to_end(tab);
                            }
                        }
                        Err(e) => {
                            let name = tab.title();
                            self.errors
                                .push_back(format!("Couldn't reload {name}:\n{e}"));
                        }
                    }
                }
                Done::Loaded { path, result } => {
                    self.loading -= 1;
                    let create = self.create_missing.remove(&path);
                    let skip_recent = self.skip_recent.remove(&path);
                    let restored = self.restoring.take_if(|r| r.path == path);
                    match result {
                        Ok(_) | Err(_)
                            if self.tabs.iter().any(|t| t.doc.path.as_ref() == Some(&path)) => {}
                        Ok(loaded) => {
                            // Browsing search results isn't choosing files to come back to,
                            // and restored files were added when first opened.
                            if !skip_recent {
                                self.recent.add(&path);
                            }
                            let max_cols = loaded.max_cols;
                            self.add_tab(Doc::from_loaded(loaded), max_cols);
                            if let Some(r) = &restored {
                                self.finish_restore(r);
                            }
                            if let Some((_, line, cols)) =
                                self.pending_select.take_if(|(p, ..)| *p == path)
                            {
                                select_at(self.tab_mut(), line, cols);
                            }
                        }
                        Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
                            self.add_tab(Doc::new(Some(path)), 0);
                        }
                        // A file of the last session that's gone or unreadable: skipped, unless
                        // it had unsaved changes; those come back under its name.
                        Err(_) if restored.is_some() => {
                            if let Some(r) = restored.as_ref().filter(|r| r.backup.is_some()) {
                                self.add_tab(Doc::new(Some(path.clone())), 0);
                                self.finish_restore(r);
                            }
                        }
                        Err(e) => {
                            // E.g. a recent file that was deleted or moved since.
                            if e.kind() == std::io::ErrorKind::NotFound {
                                self.recent.remove(&path);
                            }
                            self.errors
                                .push_back(format!("Couldn't open {}:\n{e}", path.display()));
                        }
                    }
                    if restored.is_some() {
                        self.next_restore();
                    }
                }
                Done::Saved {
                    tab,
                    path,
                    state,
                    text,
                    result,
                    stamp,
                } => {
                    let Some(i) = self.index(tab) else { continue };
                    let tab = &mut self.tabs[i];
                    tab.busy = false;
                    match result {
                        Ok(()) if tab.doc.path.as_ref() == Some(&path) => {
                            tab.doc.mark_saved(state, text);
                            // Our own save: not a change by another program.
                            tab.doc.disk = stamp;
                            tab.disk_notice = None;
                            self.recent.add(&path);
                        }
                        Ok(()) => {}
                        Err(e) => {
                            self.errors
                                .push_back(format!("Couldn't save {}:\n{e}", path.display()));
                            self.stop_closing();
                        }
                    }
                }
                Done::Exported { path, result } => {
                    if let Err(e) = result {
                        self.errors
                            .push_back(format!("Couldn't save {}:\n{e}", path.display()));
                    }
                }
                Done::Picked { pick, result } => self.picked(pick, result),
            }
        }
    }

    fn picked(&mut self, pick: Pick, result: zbus::Result<Option<Vec<PathBuf>>>) {
        if let Pick::SaveAs(id) = pick
            && let Some(i) = self.index(id)
        {
            self.tabs[i].busy = false;
        }
        match (pick, result) {
            (Pick::Open, Ok(Some(paths))) => paths.into_iter().for_each(|p| self.open_path(p)),
            (Pick::SaveAs(id), Ok(Some(paths))) => {
                if let (Some(i), Some(path)) = (self.index(id), paths.into_iter().next()) {
                    self.tabs[i].doc.path = Some(path);
                    self.save(id, false);
                }
            }
            (Pick::Folder, Ok(Some(paths))) => {
                if let Some(folder) = paths.first() {
                    self.find_in_files.folder = folder.display().to_string();
                }
            }
            (Pick::Png(id), Ok(Some(paths))) => {
                if let (Some(i), Some(path)) = (self.index(id), paths.into_iter().next())
                    && let Some(plot) = &self.tabs[i].plot
                {
                    // The picture is taken of the next frame: show the plot in it.
                    self.active = i;
                    self.jobs.save_png(path, plot.area);
                }
            }
            (Pick::Open | Pick::Folder | Pick::Png(_), Ok(None)) => {}
            (Pick::SaveAs(_), Ok(None)) => self.stop_closing(),
            (pick, Err(_)) => {
                let suggestion = match pick {
                    Pick::Open | Pick::Folder => {
                        files::dialog_folder(self.tab().doc.path.as_deref())
                    }
                    Pick::SaveAs(id) => self.index(id).map(|i| {
                        let tab = &self.tabs[i];
                        tab.doc.path.clone().unwrap_or_else(|| {
                            files::dialog_folder(None)
                                .unwrap_or_default()
                                .join(tab.title())
                        })
                    }),
                    Pick::Png(id) => self.index(id).map(|i| {
                        let name = format!("{}.png", self.tabs[i].title());
                        files::dialog_folder(None).unwrap_or_default().join(name)
                    }),
                };
                let text = suggestion
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                if let Pick::SaveAs(id) = pick
                    && let Some(i) = self.index(id)
                {
                    self.tabs[i].busy = true;
                }
                self.path_box = Some((pick, text));
            }
        }
    }

    fn run(&mut self, ctx: &egui::Context, command: Command) {
        let id = self.tab().id;
        match command {
            Command::New => self.add_tab(Doc::new(None), 0),
            Command::Open => {
                let folder = files::dialog_folder(self.tab().doc.path.as_deref());
                self.jobs.pick(Pick::Open, folder, String::new());
            }
            Command::Save => self.save(self.tabs[self.target()].id, false),
            Command::SaveAs => self.save(self.tabs[self.target()].id, true),
            Command::Close => self.close(id),
            Command::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
            Command::Undo | Command::Redo => {
                let target = self.target();
                let tab = &mut self.tabs[target];
                if command == Command::Undo {
                    tab.doc.undo();
                } else {
                    tab.doc.redo();
                }
                tab.view.reveal();
            }
            Command::Cut => {
                let target = self.target();
                editor::cut(ctx, &mut self.tabs[target].doc);
            }
            Command::Copy => editor::copy(ctx, &self.tabs[self.target()].doc),
            Command::Paste => ctx.send_viewport_cmd(ViewportCommand::RequestPaste),
            Command::SelectAll => {
                let target = self.target();
                editor::select_all(&mut self.tabs[target].doc);
            }
            Command::Find | Command::Replace => {
                let tab = &self.tabs[self.active];
                self.find.open(&tab.doc, command == Command::Replace);
            }
            Command::FindInFiles => {
                let doc = &self.tabs[self.active].doc;
                let folder = files::dialog_folder(doc.path.as_deref());
                self.find_in_files
                    .show(folder.as_deref(), &doc.selected_text());
            }
            Command::FindNext | Command::FindPrevious if !self.find.open => {
                self.find.open(&self.tabs[self.active].doc, false);
            }
            Command::FindNext => self.pending_step = Some(true),
            Command::FindPrevious => self.pending_step = Some(false),
            Command::GoToLine => self.goto = Some(String::new()),
            Command::Compare => {
                self.comparing = match self.comparing {
                    Some(_) => None,
                    None => self.tab().is_text().then_some(id),
                };
            }
            Command::Plot => {
                let tab = self.tab();
                if tab.is_text() {
                    // A selection of several lines plots only that (a table has two rows or
                    // more), so a leftover find match doesn't hide the file's data.
                    // shortcut: read on the UI thread, tens of ms for a few MB; move it to a
                    // job if bigger files stall.
                    let selected = tab.doc.selected_text();
                    let text = match selected.contains('\n') {
                        true => selected,
                        false => tab.doc.rope.to_string(),
                    };
                    self.plot_dialog = Some(plot::Dialog::new(tab.title(), &text));
                }
            }
            Command::NextTab => self.active = (self.active + 1) % self.tabs.len(),
            Command::PreviousTab => {
                self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
            }
            Command::ZoomIn => self.zoom_by(1.1),
            Command::ZoomOut => self.zoom_by(1.0 / 1.1),
            Command::ZoomReset => self.zoom = 1.0,
            Command::OpenRecent(i) => {
                if let Some(path) = self.recent.paths().get(i).cloned() {
                    self.open_path(path);
                }
            }
            Command::ClearRecent => self.recent.clear(),
            Command::WordWrap => {
                self.settings.word_wrap = !self.settings.word_wrap;
                self.settings.save();
                // Keep the cursor in view: the lines above it change height.
                self.tab_mut().view.reveal();
            }
            Command::Whitespace => {
                self.settings.show_whitespace = !self.settings.show_whitespace;
                self.settings.save();
            }
            Command::LineEndings(eol) => eol.apply(&mut self.tab_mut().doc),
            Command::Encoding(encoding) => encoding.apply(&mut self.tab_mut().doc),
            Command::FoldLevel | Command::UnfoldLevel | Command::FoldAll | Command::UnfoldAll => {
                let tab_width = self.settings.tab_width;
                let tab = &mut self.tabs[self.active];
                let fold = match command {
                    Command::FoldLevel => editor::fold_level,
                    Command::UnfoldLevel => editor::unfold_level,
                    Command::FoldAll => editor::fold_all,
                    _ => editor::unfold_all,
                };
                fold(&mut tab.doc, &mut tab.view, tab_width);
                tab.view.reveal();
            }
            Command::Tail => {
                let tab = self.tab_mut();
                tab.tail = !tab.tail;
                if tab.tail {
                    to_end(tab);
                }
            }
        }
    }

    fn font_size(&self) -> f32 {
        (self.settings.font_size * self.zoom).clamp(MIN_FONT, MAX_FONT)
    }

    /// Stops at the smallest and largest text size, so zooming back reacts at once.
    fn zoom_by(&mut self, factor: f32) {
        let size = self.settings.font_size;
        self.zoom = (self.zoom * factor).clamp(MIN_FONT / size, MAX_FONT / size);
    }

    fn modal_open(&self) -> bool {
        self.asking.is_some()
            || self.updates.is_open()
            || self.goto.is_some()
            || self.path_box.is_some()
            || self.settings_open
            || self.plot_dialog.is_some()
            || !self.errors.is_empty()
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let mut command = None;
        let mut wrap = self.settings.word_wrap;
        let mut whitespace = self.settings.show_whitespace;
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
                item(ui, "New", "Ctrl+N", Command::New);
                item(ui, "Open…", "Ctrl+O", Command::Open);
                ui.menu_button("Open Recent", |ui| {
                    let paths = self.recent.paths();
                    if paths.is_empty() {
                        ui.add_enabled(false, egui::Button::new("No recent files"));
                    }
                    for (i, path) in paths.iter().enumerate() {
                        item(ui, &menu_path(path), "", Command::OpenRecent(i));
                    }
                    if !paths.is_empty() {
                        ui.separator();
                        item(ui, "Clear Recent", "", Command::ClearRecent);
                    }
                });
                item(ui, "Save", "Ctrl+S", Command::Save);
                item(ui, "Save As…", "Ctrl+Shift+S", Command::SaveAs);
                item(ui, "Close", "Ctrl+W", Command::Close);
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
                item(ui, "Select All", "Ctrl+A", Command::SelectAll);
                ui.separator();
                item(ui, "Find…", "Ctrl+F", Command::Find);
                item(ui, "Replace…", "Ctrl+H", Command::Replace);
                item(ui, "Find in Files…", "Ctrl+Shift+F", Command::FindInFiles);
                item(ui, "Go to Line…", "Ctrl+G", Command::GoToLine);
            });
            ui.menu_button("View", |ui| {
                item(ui, "Zoom In", "Ctrl++", Command::ZoomIn);
                item(ui, "Zoom Out", "Ctrl+-", Command::ZoomOut);
                item(ui, "Reset Zoom", "Ctrl+0", Command::ZoomReset);
                ui.separator();
                ui.checkbox(&mut wrap, "Word Wrap");
                ui.checkbox(&mut whitespace, "Show Whitespace");
                ui.menu_button("Collapse", |ui| {
                    item(
                        ui,
                        "Collapse One Level",
                        "Alt+Shift+Left",
                        Command::FoldLevel,
                    );
                    item(
                        ui,
                        "Expand One Level",
                        "Alt+Shift+Right",
                        Command::UnfoldLevel,
                    );
                    item(ui, "Collapse All", "Alt+Shift+Up", Command::FoldAll);
                    item(ui, "Expand All", "Alt+Shift+Down", Command::UnfoldAll);
                });
            });
            ui.menu_button("Tools", |ui| {
                item(ui, "Plot Data…", "", Command::Plot);
                item(ui, "Compare With…", "", Command::Compare);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::gear_button(ui).on_hover_text("Settings").clicked() {
                    self.settings_open = true;
                }
                self.updates.version_label(ui);
            });
        });
        if wrap != self.settings.word_wrap {
            command = Some(Command::WordWrap);
        }
        if whitespace != self.settings.show_whitespace {
            command = Some(Command::Whitespace);
        }
        command
    }

    /// Icon buttons for the common file commands, with the shortcuts in their tooltips.
    fn toolbar(&self, ui: &mut egui::Ui) -> Option<Command> {
        let tab = self.tab();
        let doc = &tab.doc;
        let saves = &self.tabs[self.target()].doc;
        let can_save = saves.is_dirty() && saves.read_only.is_none();
        let mut command = None;
        ui.horizontal(|ui| {
            // `toggle`: Some(on) for buttons that stay pressed while on.
            let mut button = |ui: &mut egui::Ui, icon, hint, enabled, toggle: Option<bool>, c| {
                let icon = egui::RichText::new(icon).size(16.0);
                let button = match toggle {
                    Some(on) => toggle_button(ui, on, icon),
                    None => egui::Button::new(icon).frame_when_inactive(false),
                };
                if ui
                    .add_enabled(enabled, button)
                    .on_hover_text(hint)
                    .on_disabled_hover_text(hint)
                    .clicked()
                {
                    command = Some(c);
                }
            };
            let new = "New (Ctrl+N)";
            button(ui, icon::FILE_PLUS, new, true, None, Command::New);
            let open = "Open… (Ctrl+O)";
            button(ui, icon::FOLDER_OPEN, open, true, None, Command::Open);
            let save = "Save (Ctrl+S)";
            button(ui, icon::FLOPPY_DISK, save, can_save, None, Command::Save);
            ui.separator();
            let wrap = "Word wrap";
            let on = Some(self.settings.word_wrap);
            button(
                ui,
                icon::ARROW_U_DOWN_LEFT,
                wrap,
                true,
                on,
                Command::WordWrap,
            );
            let on = Some(self.settings.show_whitespace);
            let whitespace = "Show whitespace";
            button(
                ui,
                icon::PARAGRAPH,
                whitespace,
                true,
                on,
                Command::Whitespace,
            );
            let (enabled, on) = (doc.path.is_some(), Some(tab.tail));
            button(ui, icon::QUEUE, "Tail file", enabled, on, Command::Tail);
            ui.separator();
            let enabled = tab.is_text();
            button(
                ui,
                icon::CHART_SCATTER,
                "Plot data",
                enabled,
                None,
                Command::Plot,
            );
            let on = Some(self.comparing.is_some());
            let hint = "Compare with another tab";
            button(ui, icon::TEXT_COLUMNS, hint, enabled, on, Command::Compare);
        });
        command
    }

    /// Returns true when the empty space next to the tabs was double-clicked (a new file).
    fn tab_bar(&mut self, ui: &mut egui::Ui) -> bool {
        // Added before the tabs, so the tabs (on top) still get their own clicks.
        let background = ui.interact(ui.max_rect(), tab_bar_id(), egui::Sense::click());
        let (mut activate, mut close) = (None, None);
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, tab) in self.tabs.iter().enumerate() {
                    let dot = if tab.doc.is_dirty() { "● " } else { "" };
                    let title = format!("{dot}{}", tab.title());
                    let (label, x) = tab_button(ui, tab.id, &title, i == self.active);
                    let label = match &tab.doc.path {
                        Some(path) => label.on_hover_text(path.display().to_string()),
                        None => label,
                    };
                    if label.clicked() {
                        activate = Some(i);
                    }
                    if label.middle_clicked() || x.on_hover_text("Close (Ctrl+W)").clicked() {
                        close = Some(tab.id);
                    }
                }
            });
        });
        if let Some(i) = activate {
            match self.comparing.and_then(|from| self.index(from)) {
                // The tab to compare with: another text tab.
                Some(from) if from != i && self.tabs[i].is_text() => {
                    self.comparing = None;
                    self.add_compare(from, i);
                }
                Some(_) => {}
                None => self.active = i,
            }
        }
        if let Some(id) = close {
            self.close(id);
        }
        background.double_clicked()
    }

    /// The status bar; a click on Ln/Col asks for Go to line, the line-endings menu for
    /// other line endings.
    fn status_bar(&self, ui: &mut egui::Ui) -> Option<Command> {
        if !self.tab().is_text() {
            return None;
        }
        let doc = &self.tab().doc;
        let mut command = None;
        // Plain labels: an arrow over them, not a text cursor.
        ui.style_mut().interaction.selectable_labels = false;
        ui.horizontal(|ui| {
            let (line, col) = editor::line_col(doc);
            let lines = doc.rope.len_lines();
            let position = egui::Button::new(format!("Ln {line}/{lines}, Col {col}"))
                .frame_when_inactive(false);
            if ui
                .add(position)
                .on_hover_text("Go to line (Ctrl+G)")
                .clicked()
            {
                command = Some(Command::GoToLine);
            }
            if !doc.others.is_empty() {
                ui.separator();
                ui.label(format!("{} carets", doc.others.len() + 1));
            }
            if !doc.sel.is_empty() {
                let range = doc.sel.range();
                let lines =
                    doc.rope.char_to_line(range.end) - doc.rope.char_to_line(range.start) + 1;
                ui.separator();
                ui.label(if lines > 1 {
                    format!("Sel {} ({lines} lines)", range.len())
                } else {
                    format!("Sel {}", range.len())
                });
            }
            if self.loading > 0 {
                ui.separator();
                ui.spinner();
                ui.label("Opening…");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(self.tab().view.highlight.name().unwrap_or("Plain text"));
                ui.separator();
                let editable = doc.read_only.is_none();
                let options = Encoding::ALL.map(|e| (e.menu_label().to_owned(), doc.encoding == e));
                let hint = "Encoding: click to save in another";
                let label = doc.encoding.label().to_owned();
                if let Some(i) = status_menu(ui, label, hint.into(), editable, &options) {
                    command = Some(Command::Encoding(Encoding::ALL[i]));
                }
                ui.separator();
                let (text, hint) = if doc.mixed_eol {
                    let hint = format!(
                        "The file mixes line endings; saving writes {} everywhere.",
                        doc.eol.label()
                    );
                    (format!("Mixed → {}", doc.eol.label()), hint)
                } else {
                    let hint = "Line endings: click to change".to_owned();
                    (doc.eol.label().to_owned(), hint)
                };
                let endings = [LineEnding::Lf, LineEnding::Crlf];
                let options = endings.map(|eol| {
                    let label = format!("{} ({})", eol.label(), eol.systems());
                    (label, doc.eol == eol && !doc.mixed_eol)
                });
                if let Some(i) = status_menu(ui, text, hint, editable, &options) {
                    command = Some(Command::LineEndings(endings[i]));
                }
                if (self.zoom - 1.0).abs() > 0.01 {
                    ui.separator();
                    ui.label(format!("{:.0}%", self.zoom * 100.0));
                }
                if doc.read_only.is_some() {
                    ui.separator();
                    ui.colored_label(ui.visuals().warn_fg_color, "Read-only");
                }
            });
        });
        command
    }

    fn modals(&mut self, ctx: &egui::Context) {
        // Restart into an installed update: quit the normal way (unsaved work is kept for the
        // next start) and reopen the files that are open now.
        if self.updates.show(ctx) {
            self.reopen = self
                .tabs
                .iter()
                .filter_map(|t| t.doc.path.clone())
                .collect();
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if let Some(error) = self.errors.front() {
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
                self.errors.pop_front();
            }
            return;
        }

        if let Some(id) = self.asking {
            let title = self
                .index(id)
                .map(|i| self.tabs[i].title())
                .unwrap_or_default();
            let mut answer = None;
            let modal = egui::Modal::new(egui::Id::unique("unsaved")).show(ctx, |ui| {
                ui.label(egui::RichText::new(format!("Save changes to {title}?")).strong());
                ui.label("Your changes are lost if you don't save them.");
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        answer = Some(None);
                    }
                    if ui.button("Don't Save").clicked() {
                        answer = Some(Some(false));
                    }
                    if ui.button("Save").clicked() {
                        answer = Some(Some(true));
                    }
                });
            });
            if let Some(answer) = answer.or(modal.should_close().then_some(None)) {
                self.answer_unsaved(id, answer);
            }
            return;
        }

        if let Some((pick, text)) = &mut self.path_box {
            let pick = *pick;
            let mut answer = None;
            let modal = egui::Modal::new(egui::Id::unique("path_box")).show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    egui::RichText::new(match pick {
                        Pick::Open => "Open file",
                        Pick::SaveAs(_) => "Save as",
                        Pick::Folder => "Folder to search",
                        Pick::Png(_) => "Save plot as PNG",
                    })
                    .strong(),
                );
                let field = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
                // Before taking the focus back: `lost_focus` reads the focus as it is now.
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                field.request_focus();
                ui.weak("No file dialog is available on this desktop; type the full path.");
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        answer = Some(None);
                    }
                    if ui.button("OK").clicked() || entered {
                        answer = Some(Some(PathBuf::from(text.trim())));
                    }
                });
            });
            let answer = answer.or(modal.should_close().then_some(None));
            if let Some(answer) = answer {
                self.path_box = None;
                let path = answer
                    .filter(|p| !p.as_os_str().is_empty())
                    .and_then(|p| std::path::absolute(p).ok());
                self.picked(pick, Ok(path.map(|p| vec![p])));
            }
            return;
        }

        if let Some(text) = &mut self.goto {
            let lines = self.tabs[self.active].doc.rope.len_lines();
            let mut done = None;
            let modal = egui::Modal::new(egui::Id::unique("goto")).show(ctx, |ui| {
                ui.label(egui::RichText::new("Go to line").strong());
                let field = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(format!("1 – {lines}"))
                        .desired_width(160.0),
                );
                // Before taking the focus back: `lost_focus` reads the focus as it is now.
                if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = Some(text.trim().parse::<usize>().ok());
                }
                field.request_focus();
            });
            if done.is_some() || modal.should_close() {
                self.goto = None;
                if let Some(Some(line)) = done {
                    let tab = &mut self.tabs[self.active];
                    editor::go_to_line(&mut tab.doc, &mut tab.view, line.saturating_sub(1));
                }
            }
            return;
        }

        if let Some(dialog) = &mut self.plot_dialog {
            let plot_tabs: Vec<(u64, String)> = (self.tabs.iter())
                .filter_map(|t| Some((t.id, t.plot.as_ref()?.name.clone())))
                .collect();
            match dialog.show(ctx, &plot_tabs) {
                None => {}
                Some(plot::Answer::Cancel) => self.plot_dialog = None,
                Some(plot::Answer::Plot(chart, target)) => {
                    self.plot_dialog = None;
                    self.add_chart(chart, target);
                }
            }
            return;
        }

        if self.settings_open {
            let s = &mut self.settings;
            let checked_before = s.check_updates;
            let mut changed = false;
            self.settings_open = widgets::settings_modal(ctx, |ui| {
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([20.0, 12.0])
                    .show(ui, |ui| {
                        ui.label("Theme");
                        ui.horizontal(|ui| {
                            for choice in ThemeChoice::ALL {
                                if ui
                                    .selectable_label(s.theme.choice() == choice, choice.label())
                                    .clicked()
                                {
                                    s.set_theme(ui.ctx(), choice);
                                }
                            }
                        });
                        ui.end_row();
                        ui.label("Font size");
                        let slider =
                            ui.add(egui::Slider::new(&mut s.font_size, FONT_SIZES).step_by(1.0));
                        changed |= slider.drag_stopped() || (slider.changed() && !slider.dragged());
                        ui.end_row();
                        ui.label("Tab width");
                        ui.horizontal(|ui| {
                            for w in TAB_WIDTHS {
                                changed |= ui
                                    .selectable_value(&mut s.tab_width, w, w.to_string())
                                    .clicked();
                            }
                        });
                        ui.end_row();
                        ui.label("Indent with");
                        ui.horizontal(|ui| {
                            changed |= ui
                                .selectable_value(&mut s.insert_spaces, true, "Spaces")
                                .clicked();
                            changed |= ui
                                .selectable_value(&mut s.insert_spaces, false, "Tabs")
                                .clicked();
                        });
                        ui.end_row();
                        ui.label("Recent files");
                        let count = ui
                            .add(egui::DragValue::new(&mut s.recent_files).range(0..=recent::MAX))
                            .on_hover_text("How many files File > Open Recent lists; 0 for none");
                        changed |= count.drag_stopped() || (count.changed() && !count.dragged());
                        ui.end_row();
                        ui.label("Updates");
                        changed |= ui
                            .checkbox(&mut s.check_updates, "Check for update on start")
                            .changed();
                        ui.end_row();
                    });
            });
            if changed {
                s.save();
                self.recent.set_limit(s.recent_files);
            }
            if s.check_updates && !checked_before {
                self.updates.check(ctx);
            }
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        // Now, while the window (and the Wayland connection the thread uses) still exists.
        if let Some(wayland) = &mut self.wayland {
            wayland.stop();
        }
        // Before a restart after an update: that one becomes the running mi-noter.
        if let Some(instance) = &self.instance {
            instance.stop();
        }
        // Quit the old way (asking about each unsaved tab): the files as they were when the
        // quit started. Else the last snapshot was written when the window was asked to close.
        if !self.quit_kept
            && let Some(paths) = self.keep_paths.clone()
        {
            let session = self.quit_session.take().unwrap_or_else(|| self.session());
            let writes = Vec::new();
            let _ = (self.keeper)
                .send(session::Snapshot {
                    paths,
                    writes,
                    session,
                })
                .recv();
        }
        session::save_window(&self.window);
        self.updates.restart_on_exit(&self.reopen);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.input(|i| self.window.update(i));
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_now {
            // Unsaved text is kept for the next start, so quitting doesn't ask. If it can't be
            // written, or a save is still running, quitting asks about each unsaved tab.
            let unsaved = self.tabs.iter().any(|t| t.doc.is_dirty());
            let busy = self.tabs.iter().any(|t| t.busy);
            // Usually nothing left to write but the session: the rest was kept along the way.
            // Waits for any snapshot still being written, which goes first.
            let kept = match &self.keep_paths {
                Some(paths) if !busy => {
                    let (snapshot, _) = self.snapshot(paths);
                    match self.keeper.send(snapshot).recv() {
                        Ok(Ok(())) => true,
                        Ok(Err(e)) => {
                            self.errors.push_back(format!(
                                "Couldn't keep the unsaved changes for the next start:\n{e}"
                            ));
                            false
                        }
                        Err(_) => false,
                    }
                }
                _ => false,
            };
            if kept {
                self.quit_kept = true;
            } else if unsaved || busy {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.quitting = true;
                self.quit_session = Some(self.session());
                self.closing = self.tabs.iter().map(|t| t.id).collect();
            }
        }
        self.finished_jobs();
        self.keep(&ctx);
        // Files dropped on the window, on X11 (on Wayland they come as `Done::Open`).
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        dropped.into_iter().for_each(|p| self.open_path(p));

        let modal = self.modal_open();
        let menu = egui::Panel::top("menu")
            .show(ui, |ui| self.menu_bar(ui))
            .inner;
        let toolbar = egui::Panel::top("toolbar")
            .show(ui, |ui| self.toolbar(ui))
            .inner;
        if modal {
            ctx.memory_mut(|m| m.surrender_focus(editor_id()));
        } else {
            let mut commands: Vec<Command> = ctx.input_mut(|i| {
                SHORTCUTS
                    .iter()
                    .filter(|(mods, key, _)| {
                        i.consume_shortcut(&KeyboardShortcut::new(*mods, *key))
                    })
                    .map(|&(_, _, c)| c)
                    .collect()
            });
            if self.find.open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.find.open = false;
            }
            // In a plot tab, Ctrl+wheel and pinching zoom the plot, not the text.
            let zoom = ctx.input(|i| i.zoom_delta());
            if zoom != 1.0 && self.tab().plot.is_none() {
                self.zoom_by(zoom);
            }
            commands.extend(menu.or(toolbar));
            for command in commands {
                self.run(&ctx, command);
            }
        }
        if egui::Panel::top("tabs")
            .show(ui, |ui| self.tab_bar(ui))
            .inner
            && !modal
        {
            self.run(&ctx, Command::New);
        }
        if let Some(from) = self.comparing {
            match self.index(from) {
                Some(i) => {
                    let text = format!("Click the tab to compare {} with.", self.tabs[i].title());
                    let cancel = egui::Panel::top("compare_pick")
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(text);
                                ui.button("Cancel").clicked()
                            })
                            .inner
                        })
                        .inner;
                    if cancel || ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                        self.comparing = None;
                    }
                }
                None => self.comparing = None,
            }
        }
        if let Some(command) = egui::Panel::bottom("status")
            .show(ui, |ui| self.status_bar(ui))
            .inner
            && !modal
        {
            self.run(&ctx, command);
        }
        if self.find_in_files.open {
            let action = egui::Panel::bottom("find_in_files")
                .resizable(true)
                .default_size(220.0)
                .show(ui, |ui| self.find_in_files.ui(ui))
                .inner;
            match action {
                search::Action::None => {}
                search::Action::PickFolder => {
                    let folder = Some(PathBuf::from(self.find_in_files.folder.trim()))
                        .filter(|f| f.is_dir())
                        .or_else(|| files::dialog_folder(self.tab().doc.path.as_deref()));
                    self.jobs.pick(Pick::Folder, folder, String::new());
                }
                search::Action::Open(path, line, cols) => self.open_at(path, line, cols),
                search::Action::Close => self.find_in_files.open = false,
            }
        }

        let tab = &mut self.tabs[self.active];
        let matches = self.find.matches(&ctx, tab.id, &tab.doc).to_vec();
        let fresh = self.find.up_to_date(tab.id, &tab.doc);
        if !self.find.open || self.find.query.text.is_empty() {
            self.pending_step = None;
        }
        if let Some(forward) = self.pending_step
            && fresh
        {
            self.pending_step = None;
            if let Some(m) = find::step(&matches, tab.doc.sel, forward) {
                tab.doc.select(Selection {
                    anchor: m.start,
                    head: m.end,
                });
                tab.doc.break_undo_group();
                tab.view.reveal();
            }
        }
        if self.find.open && tab.is_text() {
            let action = egui::Panel::bottom("find")
                .show(ui, |ui| self.find.ui(ui, &tab.doc, &matches))
                .inner;
            match action {
                Action::None => {}
                Action::Next => self.pending_step = Some(true),
                Action::Previous => self.pending_step = Some(false),
                // Stale matches may point past the end of the text; the next step catches up.
                Action::Replace => {
                    if fresh {
                        self.find.replace_one(&mut tab.doc, &matches);
                    }
                    self.pending_step = Some(true);
                }
                Action::ReplaceAll => {
                    self.find.replace_all(&mut tab.doc);
                    tab.view.reveal();
                }
                Action::Close => self.find.open = false,
            }
        }

        let style = editor::Style {
            font: egui::FontId::monospace(self.font_size()),
            tab_width: self.settings.tab_width,
            insert_spaces: self.settings.insert_spaces,
            wrap: self.settings.word_wrap,
            whitespace: self.settings.show_whitespace,
        };
        // A compare tab works on its sides' documents too.
        let sides = (self.tab().compare.as_ref())
            .and_then(|c| Some([self.index(c.sides[0])?, self.index(c.sides[1])?]));
        let titles = sides.map(|s| s.map(|i| self.tabs[i].title()));
        let (tab, compared) = match sides {
            Some([a, b]) => {
                let [tab, a, b] = (self.tabs.get_disjoint_mut([self.active, a, b]))
                    .expect("a compare tab and its sides are three tabs");
                (tab, Some([&mut a.doc, &mut b.doc]))
            }
            None => (&mut self.tabs[self.active], None),
        };
        // Save As may have given it another kind of file.
        if tab.view.highlight.path() != tab.doc.path.as_deref() {
            tab.view.highlight =
                highlight::Highlight::for_file(tab.doc.path.as_deref(), &tab.doc.rope);
        }
        let mut disk_answer = None;
        let mut save_png = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                if let Some(plot) = &mut tab.plot {
                    egui::Frame::NONE.inner_margin(8.0).show(ui, |ui| {
                        save_png = matches!(plot.show(ui, tab.id), plot::TabAction::SavePng);
                    });
                    return;
                }
                if let Some(cmp) = &mut tab.compare {
                    match (compared, titles) {
                        (Some(docs), Some(titles)) => {
                            compare::show(ui, cmp, docs, titles, &style, editor_id());
                        }
                        _ => {
                            ui.weak("A tab of this comparison was closed.");
                        }
                    }
                    return;
                }
                if let Some(reason) = &tab.doc.read_only {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("⚠ {reason}"));
                }
                if let Some(notice) = tab.disk_notice {
                    disk_answer = disk_bar(ui, notice);
                }
                editor::show(
                    ui,
                    editor_id(),
                    tab.id,
                    &mut tab.doc,
                    &mut tab.view,
                    &style,
                    &matches,
                );
            });
        if save_png {
            let name = format!("{}.png", self.tab().title());
            self.jobs
                .pick(Pick::Png(self.tab().id), files::dialog_folder(None), name);
        }
        // Typing goes to the editor unless something else (the find field) has the focus.
        if !modal && ctx.memory(|m| m.focused().is_none()) {
            let tab = self.tab();
            let id = match &tab.compare {
                Some(cmp) => Some(compare::pane_id(editor_id(), cmp.focus)),
                None => tab.plot.is_none().then(editor_id),
            };
            if let Some(id) = id {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }

        if let Some(answer) = disk_answer {
            self.answer_disk_notice(self.active, answer);
        }
        self.modals(&ctx);
        self.process_closing(&ctx);

        let tab = self.tab();
        let dot = if tab.doc.is_dirty() { "● " } else { "" };
        let title = format!("{dot}{} – mi-noter", tab.title());
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc::EditKind;
    use mi_kit::theme::Theme;

    fn app() -> (egui::Context, App) {
        app_with(session::Session::default(), Vec::new())
    }

    /// `session` stands for the last session's file; `paths` for files on the command line.
    fn app_with(session: session::Session, paths: Vec<PathBuf>) -> (egui::Context, App) {
        let ctx = egui::Context::default();
        // Built directly: `Settings::load` would read the real config file.
        let settings = Settings {
            theme: Arc::new(Theme::new(ThemeChoice::System)),
            font_size: 14.0,
            tab_width: 4,
            insert_spaces: true,
            check_updates: false,
            recent_files: 20,
            word_wrap: false,
            show_whitespace: false,
        };
        // Never checks for updates: tests stay off the network.
        let updates = Updates::new("mi-noter", "0.0.0");
        // Not loaded: tests never read or write the real recent list.
        let mut recent = recent::Recent::default();
        recent.set_limit(20);
        (
            ctx.clone(),
            App::new(ctx, settings, updates, recent, session, paths),
        )
    }

    /// Lets the background loads finish.
    fn wait_for_loads(app: &mut App) {
        for _ in 0..500 {
            app.finished_jobs();
            if app.loading == 0 && app.restore.is_empty() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("files didn't load");
    }

    /// Lets jobs and the watcher run until `done` is true.
    fn wait_until(app: &mut App, done: impl Fn(&App) -> bool) {
        for _ in 0..500 {
            app.finished_jobs();
            if done(app) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("didn't happen");
    }

    #[test]
    fn plot_tabs_hold_charts_and_stay_out_of_file_work() {
        let (ctx, mut app) = app();
        app.tab_mut().doc.rope = ropey::Rope::from_str("[1, 4, 9]");
        app.run(&ctx, Command::Plot);
        let chart = app.plot_dialog.take().expect("the dialog").chart();
        assert_eq!(chart.series[0].data, [[0.0, 1.0], [1.0, 4.0], [2.0, 9.0]]);
        app.add_chart(chart, None);
        assert_eq!((app.tabs.len(), app.active), (2, 1));
        assert_eq!(app.tab().title(), "plot1");
        let plot_id = app.tab().id;

        app.run(&ctx, Command::Plot);
        assert!(app.plot_dialog.is_none(), "no data to plot in a plot tab");
        app.run(&ctx, Command::Save);
        assert!(
            !app.tab().busy,
            "Ctrl+S doesn't save a plot tab as an empty file"
        );

        // Another chart into the same tab.
        app.active = 0;
        app.run(&ctx, Command::Plot);
        let chart = app.plot_dialog.take().unwrap().chart();
        app.add_chart(chart, Some(plot_id));
        assert_eq!((app.tabs.len(), app.tab().id), (2, plot_id));
        assert_eq!(app.tab().plot.as_ref().unwrap().charts.len(), 2);

        // A file opened from the plot tab gets its own tab, as from an edited one.
        app.add_tab(Doc::new(Some(PathBuf::from("/tmp/a.json"))), 0);
        assert_eq!(app.tabs.len(), 3);
        assert!(app.tabs.iter().any(|t| t.id == plot_id));
        let session = app.session();
        assert_eq!(session.tabs.len(), 1, "plot tabs aren't kept");
        assert_eq!(session.tabs[0].path, Some(PathBuf::from("/tmp/a.json")));
    }

    #[test]
    fn files_changed_on_disk_reload_quietly_or_ask() {
        let dir = std::env::temp_dir().join(format!("mi-noter-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        // Each version a different length: stamps differ even with coarse file times.
        std::fs::write(&path, "one\n").unwrap();
        let (_, mut app) = app_with(session::Session::default(), vec![path.clone()]);
        wait_for_loads(&mut app);
        let notice = |app: &App| app.tab().disk_notice;
        let i = app.active;

        std::fs::write(&path, "one\ntwo\n").unwrap();
        wait_until(&mut app, |app| app.tab().doc.rope == "one\ntwo\n");
        assert!(
            !app.tab().doc.is_dirty(),
            "no unsaved changes: reloaded quietly"
        );
        assert_eq!(notice(&app), None);

        let doc = &mut app.tab_mut().doc;
        doc.replace(doc.sel.range(), "x", EditKind::Typing);
        std::fs::write(&path, "three\n").unwrap();
        wait_until(&mut app, |app| notice(app).is_some());
        assert!(matches!(notice(&app), Some(DiskNotice::Changed(_))));
        app.answer_disk_notice(i, DiskAnswer::Keep);
        std::thread::sleep(std::time::Duration::from_millis(100));
        app.finished_jobs();
        assert_eq!(
            notice(&app),
            None,
            "kept: not asked again for the same version"
        );
        assert_eq!(app.tab().doc.rope, "xone\ntwo\n");

        std::fs::write(&path, "four\n").unwrap();
        wait_until(&mut app, |app| notice(app).is_some());
        app.answer_disk_notice(i, DiskAnswer::Reload);
        wait_until(&mut app, |app| app.tab().doc.rope == "four\n");
        assert!(!app.tab().doc.is_dirty());
        assert!(app.tab_mut().doc.undo());
        assert_eq!(
            app.tab().doc.rope,
            "xone\ntwo\n",
            "Ctrl+Z gets the edits back"
        );

        // Our own save isn't a change by another program.
        let id = app.tab().id;
        app.save(id, false);
        wait_until(&mut app, |app| !app.tab().busy);
        std::thread::sleep(std::time::Duration::from_millis(100));
        app.finished_jobs();
        assert_eq!(notice(&app), None);
        assert!(!app.tab().doc.is_dirty());

        std::fs::remove_file(&path).unwrap();
        wait_until(&mut app, |app| notice(app) == Some(DiskNotice::Gone));
        app.answer_disk_notice(i, DiskAnswer::Keep);
        assert!(
            app.tab().doc.is_dirty(),
            "kept a deleted file: Save writes it back"
        );
        assert!(app.errors.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tail_follows_the_end_of_its_own_tab_only() {
        let dir = std::env::temp_dir().join(format!("mi-noter-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (log, other) = (dir.join("a.log"), dir.join("b.txt"));
        std::fs::write(&log, "one\n").unwrap();
        std::fs::write(&other, "x\n").unwrap();
        let (ctx, mut app) = app_with(session::Session::default(), vec![log.clone(), other]);
        wait_for_loads(&mut app);
        app.active = app.index_of_path(&log).unwrap();

        app.run(&ctx, Command::Tail);
        assert_eq!(app.tab().doc.sel, Selection::cursor(4), "on: to the end");
        app.tab_mut().doc.sel = Selection::cursor(0);
        std::fs::write(&log, "one\ntwo\n").unwrap();
        wait_until(&mut app, |app| app.tab().doc.rope == "one\ntwo\n");
        assert_eq!(
            app.tab().doc.sel,
            Selection::cursor(8),
            "follows what's added"
        );
        let tails: Vec<bool> = app.tabs.iter().map(|t| t.tail).collect();
        assert_eq!(tails.iter().filter(|&&t| t).count(), 1, "only that tab");

        app.run(&ctx, Command::Tail);
        app.tab_mut().doc.sel = Selection::cursor(0);
        std::fs::write(&log, "one\ntwo\nthree\n").unwrap();
        wait_until(&mut app, |app| app.tab().doc.rope.len_chars() == 14);
        assert_eq!(app.tab().doc.sel, Selection::cursor(0), "off: stays put");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A session of files, `active` the index of the active one.
    fn files(paths: &[&PathBuf], active: usize) -> session::Session {
        session::Session {
            tabs: (paths.iter())
                .map(|p| session::SessionTab {
                    path: Some(p.to_path_buf()),
                    backup: None,
                })
                .collect(),
            active: Some(active),
        }
    }

    #[test]
    fn unsaved_tabs_come_back_from_their_backups() {
        let dir = std::env::temp_dir().join(format!("mi-noter-backup-{}", std::process::id()));
        let backups = dir.join("backup");
        std::fs::create_dir_all(&dir).unwrap();
        let (a, gone) = (dir.join("a.txt"), dir.join("gone.txt"));
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&gone, "x\n").unwrap();

        // At quit: a.txt and gone.txt edited, an untitled tab with text (active, CRLF), an
        // empty one, and a plot tab.
        let (ctx, mut app) = app_with(files(&[&a, &gone], 0), Vec::new());
        wait_for_loads(&mut app);
        app.tabs[0].doc.replace(0..0, "zero\n", EditKind::Typing);
        app.tabs[1].doc.replace(0..0, "y", EditKind::Typing);
        app.run(&ctx, Command::New);
        app.tab_mut().doc.replace(0..0, "draft", EditKind::Typing);
        LineEnding::Crlf.apply(&mut app.tab_mut().doc);
        let draft = app.active;
        app.run(&ctx, Command::New);
        app.tab_mut().doc.rope = ropey::Rope::from_str("[1, 2]");
        app.run(&ctx, Command::Plot);
        let chart = app.plot_dialog.take().unwrap().chart();
        app.add_chart(chart, None);
        app.active = draft;
        let paths = session::KeepPaths {
            session: dir.join("session"),
            backups: backups.clone(),
        };
        let (snapshot, kept) = app.snapshot(&paths);
        let session = snapshot.session.clone();
        assert_eq!(
            session.tabs.len(),
            3,
            "empty untitled and plot tabs aren't kept"
        );
        assert_eq!(session.active, Some(2));
        assert_eq!(snapshot.writes.len(), 3);
        session::write_snapshot(&snapshot).unwrap();
        for (id, k) in kept {
            let i = app.index(id).unwrap();
            app.tabs[i].kept = Some(k);
        }
        assert!(
            app.snapshot(&paths).0.writes.is_empty(),
            "unchanged: nothing to write"
        );
        app.tabs[0].doc.replace(0..0, "!", EditKind::Typing);
        assert_eq!(
            app.snapshot(&paths).0.writes.len(),
            1,
            "only the changed tab"
        );
        app.tabs[0].doc.undo();
        std::fs::remove_file(&gone).unwrap();

        // The next start: no prompts were needed, nothing is lost.
        let (ctx, mut app) = app_with(session.clone(), Vec::new());
        wait_for_loads(&mut app);
        assert!(app.errors.is_empty(), "{:?}", app.errors);
        let titles: Vec<_> = app.tabs.iter().map(Tab::title).collect();
        assert_eq!(titles, ["a.txt", "gone.txt", "Untitled 1"]);
        let texts: Vec<_> = app.tabs.iter().map(|t| t.doc.rope.to_string()).collect();
        assert_eq!(texts, ["zero\none\n", "yx\n", "draft"]);
        assert!(
            app.tabs.iter().all(|t| t.doc.is_dirty()),
            "all still unsaved"
        );
        assert_eq!((app.active, app.tab().doc.eol), (2, LineEnding::Crlf));
        app.active = 0;
        app.run(&ctx, Command::Undo);
        assert_eq!(
            app.tab().doc.rope,
            "one\n",
            "undo goes back to the file on disk"
        );
        assert!(!app.tab().doc.is_dirty());

        assert!(
            app.snapshot(&paths).0.writes.is_empty(),
            "restored tabs use their backups as they are"
        );
        assert_eq!(
            std::fs::read_dir(&backups).unwrap().count(),
            3,
            "all in use"
        );
        let empty = session::Snapshot {
            paths,
            writes: Vec::new(),
            session: session::Session::default(),
        };
        session::write_snapshot(&empty).unwrap();
        assert_eq!(
            std::fs::read_dir(&backups).unwrap().count(),
            0,
            "unused ones go"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unsaved_work_is_kept_five_seconds_after_the_last_change() {
        let dir = std::env::temp_dir().join(format!("mi-noter-keep-{}", std::process::id()));
        let (ctx, mut app) = app();
        app.keep_paths = Some(session::KeepPaths {
            session: dir.join("session"),
            backups: dir.join("backup"),
        });
        let mut frames = Frames { ctx, time: 0.0 };
        let backup = || std::fs::read_dir(dir.join("backup")).ok()?.flatten().next();
        let backup_text = || std::fs::read_to_string(backup()?.path()).ok();
        // Runs a frame `after` seconds later, and waits for the snapshot it may send.
        let mut frame = |app: &mut App, after: f64| {
            frames.time += after;
            frames.run(app, vec![]);
            for _ in 0..200 {
                if app.keeping.is_none() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
                frames.run(app, vec![]);
            }
        };
        frame(&mut app, 0.0);

        app.tab_mut().doc.replace(0..0, "a", EditKind::Typing);
        frame(&mut app, 0.0);
        frame(&mut app, 4.0);
        assert!(!dir.join("session").exists(), "not before 5 s");
        frame(&mut app, 1.1);
        assert_eq!(backup_text().as_deref(), Some("a"));
        assert!(app.tab().kept.is_some(), "noted once written");

        app.tab_mut().doc.replace(1..1, "b", EditKind::Typing);
        frame(&mut app, 0.0);
        frame(&mut app, 3.0);
        app.tab_mut().doc.replace(2..2, "c", EditKind::Typing);
        frame(&mut app, 0.0);
        frame(&mut app, 3.0);
        assert_eq!(
            backup_text().as_deref(),
            Some("a"),
            "the next change waits again"
        );
        frame(&mut app, 2.1);
        assert_eq!(backup_text().as_deref(), Some("abc"));

        let written = backup().unwrap().metadata().unwrap().modified().unwrap();
        frame(&mut app, 30.0);
        assert!(app.keep_due.is_none(), "nothing changed: nothing to write");
        assert_eq!(
            backup().unwrap().metadata().unwrap().modified().unwrap(),
            written
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn restores_the_last_session_in_order_skipping_missing_files() {
        let dir = std::env::temp_dir().join(format!("mi-noter-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|n| dir.join(n));
        for path in [&a, &b, &c] {
            std::fs::write(path, "x").unwrap();
        }
        let last = files(&[&c, &dir.join("gone.txt"), &a, &b], 2);

        let (_, mut app) = app_with(last, Vec::new());
        wait_for_loads(&mut app);
        let titles: Vec<_> = app.tabs.iter().map(Tab::title).collect();
        assert_eq!(
            titles,
            ["c.txt", "a.txt", "b.txt"],
            "in order, the gone file skipped"
        );
        assert_eq!(app.tab().title(), "a.txt", "the active tab again");
        assert!(app.errors.is_empty(), "a gone file isn't an error");
        assert!(
            app.recent.paths().is_empty(),
            "restoring doesn't reshuffle Open Recent"
        );
        assert_eq!(
            app.session(),
            files(&[&c, &a, &b], 1),
            "what gets saved on quit"
        );

        // Started with files: the session, then those files, the last one active; one that's
        // in the session already just becomes active.
        let last = files(&[&a, &c], 0);
        let (_, mut app) = app_with(last.clone(), vec![b]);
        wait_for_loads(&mut app);
        let titles: Vec<_> = app.tabs.iter().map(Tab::title).collect();
        assert_eq!(titles, ["a.txt", "c.txt", "b.txt"]);
        assert_eq!(app.tab().title(), "b.txt");
        let (_, mut app) = app_with(last, vec![dir.join("c.txt")]);
        wait_for_loads(&mut app);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tab().title(), "c.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Runs the whole app headless, one frame per event list, 50 ms apart.
    struct Frames {
        ctx: egui::Context,
        time: f64,
    }

    impl Frames {
        /// One frame; what it asks of the platform (the pointer's shape…).
        fn run(&mut self, app: &mut App, events: Vec<egui::Event>) -> egui::PlatformOutput {
            self.time += 0.05;
            let input = egui::RawInput {
                events,
                time: Some(self.time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 680.0),
                )),
                ..Default::default()
            };
            let mut frame = eframe::Frame::_new_kittest();
            let mut out = self
                .ctx
                .run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
            // No renderer here to take the font atlas.
            out.textures_delta.clear();
            out.platform_output
        }

        fn click(&mut self, app: &mut App, pos: egui::Pos2) {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.run(app, vec![egui::Event::PointerMoved(pos)]);
            self.run(app, vec![button(true)]);
            self.run(app, vec![button(false)]);
            self.time += 1.0;
        }

        fn double_click(&mut self, app: &mut App, pos: egui::Pos2) {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.run(app, vec![egui::Event::PointerMoved(pos)]);
            for _ in 0..2 {
                self.run(app, vec![button(true)]);
                self.run(app, vec![button(false)]);
            }
            // Long enough that the next press isn't a third click.
            self.time += 1.0;
        }

        /// Frames until `done` (work on threads finishing), or panics after 5 s.
        fn until(&mut self, app: &mut App, done: impl Fn(&App) -> bool) {
            for _ in 0..500 {
                self.run(app, vec![]);
                if done(app) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("didn't happen");
        }
    }

    #[test]
    fn zooming_a_plot_leaves_the_text_size_alone() {
        let (ctx, mut app) = app();
        app.tab_mut().doc.rope = ropey::Rope::from_str("[1, 4, 9]");
        app.run(&ctx, Command::Plot);
        let chart = app.plot_dialog.take().unwrap().chart();
        app.add_chart(chart, None);
        let mut frames = Frames { ctx, time: 0.0 };
        let zoom = || vec![egui::Event::Zoom(1.5)];
        frames.run(&mut app, vec![]);
        frames.run(&mut app, zoom());
        assert_eq!(app.zoom, 1.0, "the plot tab's zoom is the plot's");
        app.active = 0;
        frames.run(&mut app, zoom());
        assert_eq!(app.zoom, 1.5, "a text tab still zooms its text");
    }

    #[test]
    fn a_tab_selects_on_click_and_its_close_button_closes_it() {
        let (ctx, mut app) = app();
        app.add_tab(Doc::new(None), 0);
        let (first, second) = (app.tabs[0].id, app.tabs[1].id);
        let mut frames = Frames { ctx, time: 0.0 };
        frames.run(&mut app, vec![]);
        frames.run(&mut app, vec![]);
        let rect = |frames: &Frames, id| frames.ctx.read_response(id).unwrap().rect;

        let tab = rect(&frames, egui::Id::unique(("tab", first)));
        frames.click(&mut app, tab.left_center() + egui::vec2(10.0, 0.0));
        assert_eq!(app.tab().id, first, "clicking the title selects the tab");

        let close = rect(&frames, tab_close_id(first));
        assert!(tab.contains_rect(close), "the ✕ is inside its tab");
        frames.click(&mut app, close.center());
        assert!(app.index(first).is_none(), "the ✕ closes its own tab");
        assert_eq!(app.tab().id, second);
    }

    #[test]
    fn zoom_stops_at_its_limits_and_reacts_at_once_on_the_way_back() {
        let (ctx, mut app) = app();
        for _ in 0..100 {
            app.run(&ctx, Command::ZoomIn);
        }
        assert_eq!(app.font_size(), MAX_FONT);
        app.run(&ctx, Command::ZoomOut);
        assert!(
            app.font_size() < MAX_FONT,
            "one step back is a step smaller"
        );
        for _ in 0..100 {
            app.run(&ctx, Command::ZoomOut);
        }
        assert_eq!(app.font_size(), MIN_FONT);
        app.run(&ctx, Command::ZoomIn);
        assert!(app.font_size() > MIN_FONT);
    }

    #[test]
    fn compare_scrolls_its_sides_together_and_edits_and_saves_them() {
        let (ctx, mut app) = app();
        let dir = std::env::temp_dir().join(format!("mi-noter-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        let lines: Vec<String> = (0..200).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&a, lines.concat()).unwrap();
        let mut other = lines.clone();
        other[5] = "changed\n".into();
        other.insert(100, "added\n".into());
        std::fs::write(&b, other.concat()).unwrap();
        app.open_path(a.clone());
        app.open_path(b.clone());
        wait_for_loads(&mut app);
        // The two loads may finish in either order.
        let by_name = |app: &App, name| app.tabs.iter().position(|t| t.title() == name).unwrap();
        let (a_id, b_id) = (
            app.tabs[by_name(&app, "a.txt")].id,
            app.tabs[by_name(&app, "b.txt")].id,
        );
        app.active = by_name(&app, "a.txt");
        let mut frames = Frames { ctx, time: 0.0 };
        frames.run(&mut app, vec![]);
        app.run(&frames.ctx.clone(), Command::Compare);
        frames.run(&mut app, vec![]);
        let tab = frames.ctx.read_response(egui::Id::unique(("tab", b_id)));
        frames.click(
            &mut app,
            tab.unwrap().rect.left_center() + egui::vec2(10.0, 0.0),
        );
        assert_eq!(app.tab().title(), "a.txt ↔ b.txt");
        assert!(app.comparing.is_none());
        frames.until(&mut app, |app| {
            app.tab().compare.as_ref().unwrap().differences == 2
        });

        // The wheel over the left side scrolls the right one along.
        let pane = |frames: &Frames, k| {
            let id = compare::pane_id(editor_id(), k);
            frames.ctx.read_response(id).unwrap().rect
        };
        let left = pane(&frames, 0);
        frames.run(
            &mut app,
            vec![egui::Event::PointerMoved(
                left.min + egui::vec2(100.0, 100.0),
            )],
        );
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -500.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        };
        frames.run(&mut app, vec![wheel]);
        frames.run(&mut app, vec![]);
        frames.run(&mut app, vec![]);
        let views = &app.tab().compare.as_ref().unwrap().views;
        let (l, r) = (views[0].offset, views[1].offset);
        assert!(l.y > 100.0, "the left side scrolled: {l:?}");
        assert_eq!(l, r, "the right side follows");

        // Typing on the right edits b; Save saves the side typed in.
        let right = pane(&frames, 1);
        frames.click(&mut app, egui::pos2(right.min.x + 100.0, 200.0));
        frames.run(&mut app, vec![egui::Event::Text("x".into())]);
        assert_eq!(app.tab().compare.as_ref().unwrap().focus, 1);
        let dirty = |app: &App, id| app.tabs[app.index(id).unwrap()].doc.is_dirty();
        assert!(dirty(&app, b_id) && !dirty(&app, a_id));
        app.run(&frames.ctx.clone(), Command::Save);
        wait_until(&mut app, |app| !dirty(app, b_id));
        let saved = std::fs::read_to_string(&b).unwrap();
        assert!(saved.contains('x') && saved != other.concat());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), lines.concat());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn change_bars_show_unsaved_lines_until_saved() {
        let (ctx, mut app) = app();
        let dir = std::env::temp_dir().join(format!("mi-noter-bars-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        app.open_path(path.clone());
        wait_for_loads(&mut app);
        let mut frames = Frames { ctx, time: 0.0 };
        let bars = |app: &App| {
            let c = &app.tab().view.changes;
            (c.lines.clone(), c.deleted.clone())
        };
        frames.run(&mut app, vec![]);
        assert_eq!(bars(&app), (vec![], vec![]), "a file as read: no bars");

        // Worked out on a thread: a few frames later.
        app.tab_mut().doc.replace(4..7, "TWO", EditKind::Other);
        let changed = (vec![(1..2, editor::CHANGED)], vec![]);
        frames.until(&mut app, |app| bars(app) == changed);

        app.run(&frames.ctx.clone(), Command::Save);
        wait_until(&mut app, |app| !app.tab().doc.is_dirty());
        frames.run(&mut app, vec![]);
        assert_eq!(bars(&app), (vec![], vec![]), "saved: no bars");

        // Changes since that save only: line 1 is the saved "TWO" now. One line deleted at
        // the top.
        app.tab_mut().doc.replace(0..4, "", EditKind::Other);
        frames.until(&mut app, |app| bars(app) == (vec![], vec![0]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clicking_the_line_and_column_opens_go_to_line() {
        let (ctx, mut app) = app();
        let mut frames = Frames { ctx, time: 0.0 };
        frames.run(&mut app, vec![]);
        frames.run(&mut app, vec![]);
        // The status bar's first item, at the bottom left of the 1000×680 window.
        frames.click(&mut app, egui::pos2(40.0, 668.0));
        assert!(app.goto.is_some());
    }

    #[test]
    fn new_line_endings_make_the_file_unsaved_until_saved_with_them() {
        let (ctx, mut app) = app();
        let dir = std::env::temp_dir().join(format!("mi-noter-eol-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "one\r\ntwo\n").unwrap();
        app.open_path(path.clone());
        wait_for_loads(&mut app);
        let doc = &app.tab().doc;
        assert!(doc.mixed_eol && !doc.is_dirty());

        app.run(&ctx, Command::LineEndings(LineEnding::Lf));
        let doc = &app.tab().doc;
        assert!(doc.eol == LineEnding::Lf && !doc.mixed_eol);
        assert!(doc.is_dirty(), "unsaved: the file still has the old ones");
        app.run(&ctx, Command::Save);
        wait_until(&mut app, |app| !app.tab().doc.is_dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");

        app.run(&ctx, Command::LineEndings(LineEnding::Lf));
        assert!(
            !app.tab().doc.is_dirty(),
            "the same ones again change nothing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn collapse_keys_work_with_alt_shift_and_ctrl_alt() {
        let (ctx, mut app) = app();
        let mut frames = Frames { ctx, time: 0.0 };
        // A caret in a block that collapses moves to the end of the block's first line.
        let caret_in_block = |app: &mut App| {
            let doc = &mut app.tab_mut().doc;
            doc.select(doc::Selection::cursor(doc.len_chars() - 3));
        };
        app.tabs[0]
            .doc
            .replace(0..0, "a {\n  b\n}", EditKind::Other);
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        for mods in [ALT_SHIFT, CMD_ALT] {
            caret_in_block(&mut app);
            frames.run(&mut app, vec![key(Key::ArrowUp, mods)]);
            assert_eq!(app.tab().doc.sel.head, 3, "collapsed with {mods:?}");
            frames.run(&mut app, vec![key(Key::ArrowDown, mods)]);
        }
    }

    #[test]
    fn a_windows_1252_file_converts_on_save_and_refuses_chars_it_lacks() {
        let (ctx, mut app) = app();
        let dir = std::env::temp_dir().join(format!("mi-noter-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, b"caf\xE9\n").unwrap();
        app.open_path(path.clone());
        wait_for_loads(&mut app);
        assert_eq!(app.tab().doc.encoding, Encoding::Windows1252);
        assert_eq!(app.tab().doc.rope, "café\n");

        // "→" has no byte in Windows-1252: the save stops, the file stays as it was.
        let doc = &mut app.tab_mut().doc;
        doc.replace(0..0, "→ ", EditKind::Other);
        app.run(&ctx, Command::Save);
        wait_until(&mut app, |app| !app.errors.is_empty());
        assert!(app.errors[0].contains("can't be written in Windows-1252"));
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xE9\n");
        assert!(app.tab().doc.is_dirty());

        app.errors.clear();
        app.run(&ctx, Command::Encoding(Encoding::Utf8));
        app.run(&ctx, Command::Save);
        wait_until(&mut app, |app| !app.tab().doc.is_dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "→ café\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_status_bar_shows_an_arrow_not_a_text_cursor() {
        let (ctx, mut app) = app();
        let mut frames = Frames { ctx, time: 0.0 };
        frames.run(&mut app, vec![]);
        // "Plain text", at the bottom right.
        let over_label = egui::pos2(960.0, 668.0);
        let out = frames.run(&mut app, vec![egui::Event::PointerMoved(over_label)]);
        assert_eq!(out.cursor_icon, egui::CursorIcon::Default);
    }

    #[test]
    fn go_to_line_moves_on_enter() {
        let (ctx, mut app) = app();
        app.tabs[0]
            .doc
            .replace(0..0, "one\ntwo\nthree\nfour", EditKind::Other);
        let mut frames = Frames { ctx, time: 0.0 };
        frames.run(&mut app, vec![]);
        app.run(&frames.ctx.clone(), Command::GoToLine);
        frames.run(&mut app, vec![]);
        frames.run(&mut app, vec![egui::Event::Text("3".into())]);
        let enter = egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frames.run(&mut app, vec![enter]);
        assert!(app.goto.is_none(), "Enter closes the box");
        assert_eq!(editor::line_col(&app.tab().doc), (3, 1));
    }

    #[test]
    fn double_clicking_next_to_the_tabs_makes_a_new_file() {
        let (ctx, mut app) = app();
        let mut frames = Frames { ctx, time: 0.0 };
        frames.run(&mut app, vec![]);
        frames.run(&mut app, vec![]);
        let bar = frames.ctx.read_response(tab_bar_id()).unwrap().rect;

        frames.double_click(&mut app, bar.left_center() + egui::vec2(20.0, 0.0));
        assert_eq!(
            app.tabs.len(),
            1,
            "double-clicking a tab doesn't make a file"
        );

        frames.double_click(&mut app, bar.right_center() - egui::vec2(20.0, 0.0));
        assert_eq!(app.tabs.len(), 2, "the empty space does");
        assert_eq!(app.active, 1);
    }

    fn quit(app: &mut App, ctx: &egui::Context) {
        app.quitting = true;
        app.closing = app.tabs.iter().map(|t| t.id).collect();
        app.process_closing(ctx);
    }

    #[test]
    fn quitting_asks_about_unsaved_tabs_and_cancel_keeps_them() {
        let (ctx, mut app) = app();
        app.add_tab(Doc::new(None), 0);
        let dirty = app.tabs[1].id;
        app.tabs[1].doc.replace(0..0, "x", EditKind::Typing);
        app.active = 0;

        quit(&mut app, &ctx);
        assert_eq!(
            app.asking,
            Some(dirty),
            "the clean tab closed, the dirty one asks"
        );
        assert_eq!(app.tabs.len(), 1);
        assert!(!app.quit_now);

        app.answer_unsaved(dirty, None);
        app.process_closing(&ctx);
        assert!(!app.quitting && !app.quit_now && app.asking.is_none());
        assert_eq!(app.tabs[0].id, dirty, "Cancel keeps the unsaved tab");

        quit(&mut app, &ctx);
        app.answer_unsaved(dirty, Some(false));
        app.process_closing(&ctx);
        assert!(app.quit_now, "Don't Save lets the window close");
        assert!(app.index(dirty).is_none());
    }

    #[test]
    fn opening_a_search_result_selects_the_match() {
        let dir = std::env::temp_dir().join(format!("mi-noter-open-at-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "first\nfind me here\n").unwrap();

        let (_ctx, mut app) = app();
        app.open_at(path.clone(), 1, 5..7);
        for _ in 0..500 {
            app.finished_jobs();
            if app.loading == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            app.tab().doc.selected_text(),
            "me",
            "selected once the file loaded"
        );
        assert!(
            app.recent.paths().is_empty(),
            "search results stay out of Open Recent"
        );

        app.open_at(path, 0, 0..5);
        assert_eq!(app.tabs.len(), 1, "an open file isn't opened twice");
        assert_eq!(app.tab().doc.selected_text(), "first");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_then_close_writes_the_file_and_closes_the_tab() {
        let dir = std::env::temp_dir().join(format!("mi-noter-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "one\r\ntwo\r\n").unwrap();

        let (ctx, mut app) = app();
        app.open_path(path.clone());
        let wait = |app: &mut App, done: &dyn Fn(&App) -> bool| {
            for _ in 0..500 {
                app.finished_jobs();
                if done(app) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("background job didn't finish");
        };
        wait(&mut app, &|a| a.loading == 0);
        assert_eq!(
            app.tabs.len(),
            1,
            "the file replaced the empty Untitled tab"
        );
        let id = app.tab().id;
        assert_eq!(app.tab().doc.rope, "one\ntwo\n");
        assert_eq!(
            app.recent.paths(),
            std::slice::from_ref(&path),
            "opening adds it to Open Recent"
        );

        app.tab_mut().doc.replace(3..3, "!", EditKind::Typing);
        app.close(id);
        app.process_closing(&ctx);
        assert_eq!(app.asking, Some(id));
        app.answer_unsaved(id, Some(true));
        wait(&mut app, &|a| !a.tabs.iter().any(|t| t.busy));
        app.process_closing(&ctx);

        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"one!\r\ntwo\r\n",
            "CRLF kept"
        );
        assert!(app.index(id).is_none(), "closed once saved");
        assert_eq!(app.tabs.len(), 1, "a fresh Untitled tab remains");

        // A recent file that's gone since: an error, and it leaves the list.
        std::fs::remove_dir_all(&dir).unwrap();
        app.run(&ctx, Command::OpenRecent(0));
        wait(&mut app, &|a| a.loading == 0);
        assert!(app.recent.paths().is_empty());
        assert_eq!(app.errors.len(), 1);
    }
}
