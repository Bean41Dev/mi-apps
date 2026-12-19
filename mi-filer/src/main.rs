//! mi-filer: find any file on your disks by name, at once. A scan reads every folder the user
//! can, the index it makes is kept on disk so the last one shows at once on the next start,
//! and a search runs over it in milliseconds.

mod index;
mod scan;
mod settings;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use eframe::egui::{self, Align, Key, Layout, Modifiers, RichText, Sense, ViewportCommand};
use egui_extras::{Column as Width, TableBuilder};
use mi_kit::format::{format_bytes, local_time, read_users};
use mi_kit::instance;
use mi_kit::launch::{self, run_in_background};
use mi_kit::theme::{self, ThemeChoice};
use mi_kit::update::Updates;
use mi_kit::wayland;
use mi_kit::widgets::{self, icon};

use index::{Column, DIR, Index, LINK};
use scan::{Exclusions, Progress};
use settings::{APP, Settings};

fn main() -> eframe::Result {
    // Launched while it runs (the hotkey again): that one comes to the front instead.
    let socket = instance::socket_path(APP);
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
    if let Some(socket) = &socket
        && instance::hand_over(socket, token.as_deref(), &[])
    {
        return Ok(());
    }
    if run_in_background() {
        return Ok(());
    }
    let listener = socket.and_then(|s| instance::bind(&s).map(|l| (l, s)));
    let window = mi_kit::window::load(APP);
    let options = eframe::NativeOptions {
        viewport: window.viewport(
            egui::ViewportBuilder::default()
                .with_title(APP)
                .with_app_id(APP)
                .with_min_inner_size([560.0, 320.0]),
            [1000.0, 640.0],
        ),
        ..Default::default()
    };
    eframe::run_native(
        APP,
        options,
        Box::new(|cc| {
            let settings = Settings::load();
            theme::small_corners(&cc.egui_ctx);
            theme::solid_scroll_bars(&cc.egui_ctx);
            widgets::add_icons(&cc.egui_ctx);
            settings.theme.apply(&cc.egui_ctx);
            theme::follow_system(&cc.egui_ctx, Arc::clone(&settings.theme));
            let updates = Updates::new(APP, env!("CARGO_PKG_VERSION"));
            if settings.check_updates {
                updates.check(&cc.egui_ctx);
            }
            let mut app = App::new(cc.egui_ctx.clone(), settings, updates);
            app.window = window;
            app.index_file = index_file();
            app.scan(true);
            // Files dropped on the window mean nothing here.
            app.wayland = wayland::start(cc, APP, |_| {});
            app.instance = listener.map(|(listener, socket)| {
                let tx = app.tx.clone();
                let launched = move |_, token| tx.send(Done::Launched(token)).is_ok();
                instance::serve(listener, socket, launched, cc.egui_ctx.clone())
            });
            Ok(Box::new(app))
        }),
    )
}

/// `$XDG_CACHE_HOME/mi-filer/index`, else `~/.cache/mi-filer/index`: a scan can always make
/// it again.
fn index_file() -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(cache.join(APP).join("index"))
}

/// From the background threads.
enum Done {
    /// The index the last run saved.
    Loaded(Arc<Index>),
    Scanned {
        index: Arc<Index>,
        unreadable: usize,
    },
    Searched {
        generation: u64,
        index: Arc<Index>,
        results: Vec<u32>,
    },
    /// Another launch (the hotkey) asked for the window, with its activation token.
    Launched(Option<String>),
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    Show,
    Terminal,
    CopyPath,
}

struct App {
    ctx: egui::Context,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// What a scan reads: `/` (a folder in tests).
    root: PathBuf,
    /// Where the index is kept between runs; None: nowhere (tests).
    index_file: Option<PathBuf>,
    /// The newest index: the saved one, then each scan's.
    index: Option<Arc<Index>>,
    /// While a scan runs.
    scanning: Option<Arc<Progress>>,
    /// Folders the last scan couldn't read.
    unreadable: usize,
    query: String,
    sort: (Column, bool),
    /// The last search's results, and the index their ids are in.
    shown: Option<(Arc<Index>, Vec<u32>)>,
    /// The newest search asked for; answers to older ones are dropped.
    asked: u64,
    /// A row of `shown`.
    selected: Option<usize>,
    scroll_to_selected: bool,
    users: HashMap<u32, Arc<str>>,
    settings: Settings,
    settings_open: bool,
    exclusions_open: bool,
    new_exclusion: String,
    updates: Updates,
    wayland: Option<wayland::Wayland>,
    instance: Option<instance::Server>,
    window: mi_kit::window::Window,
    error: Option<String>,
}

impl App {
    fn new(ctx: egui::Context, settings: Settings, updates: Updates) -> Self {
        let (tx, rx) = channel();
        Self {
            ctx,
            tx,
            rx,
            root: PathBuf::from("/"),
            index_file: None,
            index: None,
            scanning: None,
            unreadable: 0,
            query: String::new(),
            sort: (Column::Name, false),
            shown: None,
            asked: 0,
            selected: None,
            scroll_to_selected: false,
            users: read_users(),
            settings,
            settings_open: false,
            exclusions_open: false,
            new_exclusion: String::new(),
            updates,
            wayland: None,
            instance: None,
            window: Default::default(),
            error: None,
        }
    }

    /// Scans in the background, saving the new index; with `load`, the saved one shows
    /// first.
    fn scan(&mut self, load: bool) {
        if self.scanning.is_some() {
            return;
        }
        let progress = Arc::new(Progress::default());
        self.scanning = Some(Arc::clone(&progress));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut skip = Exclusions::new(&self.settings.exclusions, home.as_deref());
        let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        skip.paths.extend(scan::skipped_mounts(&mounts));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let (root, file) = (self.root.clone(), self.index_file.clone());
        std::thread::spawn(move || {
            let send = |done| {
                let _ = tx.send(done);
                ctx.request_repaint();
            };
            if load && let Some(index) = file.as_deref().and_then(|f| Index::load(f).ok()) {
                send(Done::Loaded(Arc::new(index)));
            }
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            let index = Arc::new(scan::scan(&root, &skip, &progress, threads.min(16)));
            // Safety: only asks glibc to hand freed memory back. The scan threads' scratch
            // memory (each name, each path) would otherwise stay with the process.
            unsafe { libc::malloc_trim(0) };
            let unreadable = progress.unreadable.load(Relaxed);
            send(Done::Scanned {
                index: Arc::clone(&index),
                unreadable,
            });
            // Best effort: without it, the next start only waits for its scan.
            if let Some(file) = file {
                let _ = index.save(&file);
            }
        });
    }

    /// Searches the newest index for `query` in the background.
    fn search(&mut self) {
        let Some(index) = self.index.clone() else {
            return;
        };
        self.asked += 1;
        let (generation, query, (column, descending)) = (self.asked, self.query.clone(), self.sort);
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let mut results = index.search(&query);
            index.sort(&mut results, column, descending);
            let _ = tx.send(Done::Searched {
                generation,
                index,
                results,
            });
            ctx.request_repaint();
        });
    }

    fn finished(&mut self) {
        while let Ok(done) = self.rx.try_recv() {
            match done {
                Done::Loaded(index) => {
                    self.index = Some(index);
                    self.search();
                }
                Done::Scanned { index, unreadable } => {
                    self.index = Some(index);
                    self.unreadable = unreadable;
                    self.scanning = None;
                    self.search();
                }
                Done::Searched {
                    generation,
                    index,
                    results,
                } => {
                    if generation == self.asked {
                        self.shown = Some((index, results));
                        self.selected = None;
                    }
                }
                Done::Launched(token) => {
                    if let Some(wayland) = &self.wayland {
                        wayland.activate(token);
                    }
                }
            }
        }
    }

    fn act(&mut self, action: Action, index: &Index, id: u32) {
        let path = index.path(id);
        let gone = path.symlink_metadata().is_err();
        if gone && !matches!(action, Action::CopyPath) {
            self.error = Some(format!(
                "{} is gone since the last scan. Rescan to bring the results up to date.",
                path.display()
            ));
            return;
        }
        match action {
            Action::Open => self.error = launch::open(&path).err(),
            Action::Show => launch::show_in_file_manager(path),
            Action::Terminal => {
                let dir = if index.kind(id) == DIR {
                    path
                } else {
                    index.folder(id)
                };
                self.error = launch::open_terminal(&dir).err();
            }
            Action::CopyPath => self.ctx.copy_text(path.to_string_lossy().into_owned()),
        }
    }

    fn modal_open(&self) -> bool {
        self.settings_open || self.exclusions_open || self.error.is_some() || self.updates.is_open()
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, modal: bool) {
        ui.add_space(4.0);
        // In a row: a right-to-left layout alone would take the panel's whole height.
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::gear_button(ui).on_hover_text("Settings").clicked() {
                    self.settings_open = true;
                }
                self.updates.version_label(ui);
                if ui.button("Exclusions…").clicked() {
                    self.exclusions_open = true;
                }
                let rescan = egui::Button::new(format!("{} Rescan", icon::ARROWS_CLOCKWISE));
                if ui
                    .add_enabled(self.scanning.is_none(), rescan)
                    .on_hover_text(
                        "Read the disks again: the results show files as of the last scan",
                    )
                    .clicked()
                {
                    self.scan(false);
                }
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(
                            "Search file names (*.txt for wildcards, a word with / searches paths)",
                        )
                        .desired_width(f32::INFINITY),
                );
                if field.changed() {
                    self.search();
                }
                // Typing always goes to the search, whatever was clicked last.
                if !modal && ui.ctx().memory(|m| m.focused().is_none()) {
                    field.request_focus();
                }
            })
        });
        ui.add_space(2.0);
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            match &self.shown {
                Some((_, r)) if r.len() == 1 => ui.label("1 result"),
                Some((_, r)) => ui.label(format!("{} results", count(r.len()))),
                None => ui.label(""),
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(progress) = &self.scanning {
                    ui.label(format!(
                        "Scanning… {} found",
                        count(progress.found.load(Relaxed))
                    ));
                    ui.spinner();
                } else if let Some(index) = &self.index {
                    if self.unreadable > 0 {
                        ui.weak(format!(
                            "{} folders couldn't be read",
                            count(self.unreadable)
                        ))
                        .on_hover_text("Folders your user may not open, like other users' own");
                        ui.separator();
                    }
                    ui.label(format!(
                        "{} files and folders, scanned {}",
                        count(index.len().saturating_sub(1)),
                        local_time(index.scanned.max(0) as u64)
                    ));
                }
            });
        });
    }

    /// The results table; returns what was asked for a row.
    fn results(&mut self, ui: &mut egui::Ui) -> Option<(Action, usize)> {
        let Some((index, results)) = &self.shown else {
            if let Some(progress) = &self.scanning {
                ui.centered_and_justified(|ui| {
                    ui.label(format!(
                        "Scanning your disks for the first time… {} found",
                        count(progress.found.load(Relaxed))
                    ));
                });
            }
            return None;
        };
        let (mut action, mut clicked, mut sort) = (None, None, None);
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Width::initial(280.0).at_least(120.0).clip(true))
            .column(Width::remainder().at_least(160.0).clip(true))
            .column(Width::initial(90.0).at_least(60.0))
            .column(Width::initial(130.0).at_least(90.0))
            .column(Width::initial(90.0).at_least(50.0).clip(true));
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(row) = self.selected
        {
            table = table.scroll_to_row(row, None);
        }
        let columns = [
            ("Name", Column::Name),
            ("Path", Column::Path),
            ("Size", Column::Size),
            ("Modified", Column::Modified),
            ("User", Column::User),
        ];
        let (current, selected, users) = (self.sort, self.selected, &self.users);
        table
            .header(24.0, |mut header| {
                for (label, column) in columns {
                    header.col(|ui| {
                        let arrow = match current {
                            (c, false) if c == column => icon::CARET_UP,
                            (c, true) if c == column => icon::CARET_DOWN,
                            _ => "",
                        };
                        let text = RichText::new(format!("{label} {arrow}")).strong();
                        let label = egui::Label::new(text)
                            .sense(Sense::click())
                            .selectable(false);
                        if ui.add(label).clicked() {
                            // Again on the same column: the other way round.
                            sort = Some((column, current.0 == column && !current.1));
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, results.len(), |mut row| {
                    let i = row.index();
                    let id = results[i];
                    row.set_selected(selected == Some(i));
                    let truncated = |ui: &mut egui::Ui, text: RichText| {
                        ui.add(egui::Label::new(text).truncate().selectable(false));
                    };
                    row.col(|ui| {
                        let glyph = match index.kind(id) {
                            DIR => icon::FOLDER,
                            LINK => icon::LINK_SIMPLE,
                            _ => icon::FILE,
                        };
                        truncated(ui, RichText::new(format!("{glyph} {}", index.name_str(id))));
                    });
                    row.col(|ui| {
                        truncated(ui, RichText::new(index.folder(id).to_string_lossy()).weak());
                    });
                    row.col(|ui| {
                        if let Some(size) = index.size(id) {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                truncated(ui, RichText::new(format_bytes(size)));
                            });
                        }
                    });
                    row.col(|ui| {
                        truncated(
                            ui,
                            RichText::new(local_time(index.mtime(id).max(0) as u64)).weak(),
                        );
                    });
                    row.col(|ui| {
                        let uid = index.uid(id);
                        let user = users
                            .get(&uid)
                            .map_or_else(|| uid.to_string(), |u| u.to_string());
                        truncated(ui, RichText::new(user).weak());
                    });
                    let response = row.response();
                    if response.clicked() || response.secondary_clicked() {
                        clicked = Some(i);
                    }
                    if response.double_clicked() {
                        action = Some((Action::Open, i));
                    }
                    response.context_menu(|ui| {
                        for (label, a) in [
                            ("Open", Action::Open),
                            ("Show in File Manager", Action::Show),
                            ("Open Terminal Here", Action::Terminal),
                            ("Copy Path", Action::CopyPath),
                        ] {
                            if matches!(a, Action::CopyPath) {
                                ui.separator();
                            }
                            if ui.button(label).clicked() {
                                action = Some((a, i));
                            }
                        }
                    });
                });
            });
        if clicked.is_some() {
            self.selected = clicked;
        }
        if let Some(sort) = sort {
            self.sort = sort;
            self.search();
        }
        action
    }

    /// Up and Down move through the results, Enter opens the selected one (or the first).
    fn keys(&mut self) -> Option<(Action, usize)> {
        let rows = self.shown.as_ref().map_or(0, |(_, r)| r.len());
        if rows == 0 {
            return None;
        }
        let (down, up, enter) = self.ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if down || up {
            let row = match (self.selected, down) {
                (None, _) => 0,
                (Some(r), true) => (r + 1).min(rows - 1),
                (Some(r), false) => r.saturating_sub(1),
            };
            self.selected = Some(row);
            self.scroll_to_selected = true;
        }
        enter.then(|| (Action::Open, self.selected.unwrap_or(0)))
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.updates.show(ctx) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.settings_open {
            self.settings_open = settings_modal(ctx, &mut self.settings, &self.updates);
        }
        if self.exclusions_open {
            self.exclusions_modal(ctx);
        }
        if let Some(error) = &self.error {
            let modal = egui::Modal::new(egui::Id::unique("error")).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(error);
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.button("OK").clicked()
                })
                .inner
            });
            if modal.inner || modal.should_close() {
                self.error = None;
            }
        }
    }

    /// The exclusions as tags to remove, and a field to add one.
    fn exclusions_modal(&mut self, ctx: &egui::Context) {
        let (mut changed, mut close, mut rescan) = (false, false, false);
        let scanning = self.scanning.is_some();
        let (list, new) = (&mut self.settings.exclusions, &mut self.new_exclusion);
        let modal = egui::Modal::new(egui::Id::unique("exclusions")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Exclusions");
            ui.add_space(6.0);
            ui.label(
                "Folders the scan leaves out. A name leaves out every folder called that; a \
                 path starting with / or ~/ leaves out that one folder.",
            );
            ui.add_space(8.0);
            let mut remove = None;
            ui.horizontal_wrapped(|ui| {
                for (i, item) in list.iter().enumerate() {
                    egui::Frame::new()
                        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(item);
                                let x = egui::Button::new(icon::X).frame(false).small();
                                if ui.add(x).on_hover_text("Remove").clicked() {
                                    remove = Some(i);
                                }
                            });
                        });
                }
            });
            if let Some(i) = remove {
                list.remove(i);
                changed = true;
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(new)
                        .hint_text("a folder name, or /path/to/folder")
                        .desired_width(320.0),
                );
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.button("Add").clicked() || enter) && !new.trim().is_empty() {
                    let item = new.trim().to_owned();
                    if !list.contains(&item) {
                        list.push(item);
                        changed = true;
                    }
                    new.clear();
                    field.request_focus();
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.weak("Changes apply at the next scan.");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = ui.button("Close").clicked();
                    if ui
                        .add_enabled(!scanning, egui::Button::new("Rescan Now"))
                        .clicked()
                    {
                        rescan = true;
                    }
                });
            });
        });
        if changed {
            self.settings.save();
        }
        if close || rescan || modal.should_close() {
            self.exclusions_open = false;
        }
        if rescan {
            self.scan(false);
        }
    }
}

/// `1288519` as `1,288,519`.
fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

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
        // Now, while the window (and the Wayland connection the thread uses) still exists.
        if let Some(wayland) = &mut self.wayland {
            wayland.stop();
        }
        // Before a restart after an update: that one becomes the running mi-filer.
        if let Some(instance) = &self.instance {
            instance.stop();
        }
        self.updates.restart_on_exit(std::iter::empty::<&str>());
        mi_kit::window::save(APP, &self.window);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.input(|i| self.window.update(i));
        self.finished();
        if self.scanning.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let modal = self.modal_open();
        let pressed = if modal { None } else { self.keys() };
        egui::Panel::top("search").show(ui, |ui| self.top_bar(ui, modal));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        let clicked = egui::CentralPanel::default()
            .show(ui, |ui| self.results(ui))
            .inner;
        if let Some((action, row)) = pressed.or(clicked)
            && let Some((index, results)) = self.shown.clone()
            && let Some(&id) = results.get(row)
        {
            self.selected = Some(row);
            self.act(action, &index, id);
        }
        self.dialogs(&ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn app(root: &std::path::Path) -> App {
        // Built directly: `Settings::load` would read the real config file.
        let settings = Settings {
            theme: Arc::new(mi_kit::theme::Theme::new(ThemeChoice::System)),
            check_updates: false,
            exclusions: vec!["node_modules".into()],
        };
        // Never checks for updates: tests stay off the network.
        let updates = Updates::new(APP, "0.0.0");
        let mut app = App::new(egui::Context::default(), settings, updates);
        app.root = root.to_path_buf();
        app
    }

    /// Takes the background threads' answers until `done` holds (at most 10 s).
    fn until(app: &mut App, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(app) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
            app.finished();
        }
    }

    fn shown(app: &App) -> Vec<String> {
        let (index, results) = app.shown.as_ref().unwrap();
        results
            .iter()
            .map(|&i| index.name_str(i).into_owned())
            .collect()
    }

    #[test]
    fn scan_search_sort_and_the_saved_index_at_the_next_start() {
        let root = std::env::temp_dir().join(format!("mi-filer-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("docs/node_modules")).unwrap();
        std::fs::write(root.join("docs/big.txt"), vec![b'x'; 3000]).unwrap();
        std::fs::write(root.join("docs/small.txt"), "x").unwrap();
        std::fs::write(root.join("docs/node_modules/hidden.txt"), "").unwrap();
        let file = root.with_extension("index");

        let mut app = app(&root);
        app.index_file = Some(file.clone());
        app.scan(false);
        until(&mut app, |a| a.scanning.is_none() && a.shown.is_some());
        assert_eq!(
            shown(&app),
            ["big.txt", "docs", "small.txt"],
            "by name, no node_modules"
        );

        app.query = "TXT".into();
        app.search();
        app.sort = (Column::Size, true);
        app.search();
        until(&mut app, |a| {
            a.shown.as_ref().is_some_and(|(_, r)| r.len() == 2)
        });
        assert_eq!(
            shown(&app),
            ["big.txt", "small.txt"],
            "the newest search, biggest first"
        );

        // The next start shows the saved index before its own scan is done.
        until(&mut app, |_| file.exists());
        let mut next = self::app(&root.join("gone"));
        next.index_file = Some(file.clone());
        next.scan(true);
        let first = next.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            matches!(&first, Done::Loaded(ix) if ix.len() == 4),
            "root, docs and 2 files"
        );
        assert_eq!(count(1288519), "1,288,519");
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_file(&file).unwrap();
    }
}
