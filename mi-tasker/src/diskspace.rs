//! Disk space tab: pick a mounted filesystem, scan a folder one level deep (sizes include
//! everything below), drill into subfolders. Results are cached per folder for the session.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, Align, Layout, Rect, Sense, vec2};
use egui_extras::{Column, TableBuilder};

use crate::dirsize::{self, Entry, Level, Progress};
use crate::sampler;
use mi_kit::format::format_bytes;
use mi_kit::format::local_time;
use mi_kit::launch;

/// How a scan ended: a level, Ok(None) when cancelled, or why the folder couldn't be read.
type Outcome = Result<Option<Level>, String>;

/// Filled in by a worker thread when it's done.
type Done<T> = Arc<Mutex<Option<T>>>;

/// A scan running on its own thread.
struct Job {
    dir: PathBuf,
    progress: Arc<Progress>,
    /// Filled in when the scan ends.
    result: Done<Outcome>,
}

/// What the user did in the table.
enum Action {
    Open(PathBuf),
    Delete(Entry),
}

type Cache = HashMap<PathBuf, Result<Level, String>>;

pub struct DiskSpaceTab {
    stats: Arc<Mutex<sampler::Stats>>,
    /// Selected mount point.
    mount: Option<PathBuf>,
    /// Folder on screen; None until the first scan of the selected mount.
    current: Option<PathBuf>,
    /// Finished scans by folder: what makes going back up instant.
    cache: Cache,
    job: Option<Job>,
    /// Waiting for the user to confirm its deletion.
    confirm: Option<Entry>,
    /// Being deleted on its own thread; the result is filled in when done.
    deleting: Option<(Entry, Done<io::Result<()>>)>,
    /// Why the last delete failed.
    error: Option<String>,
}

impl DiskSpaceTab {
    pub fn new(stats: Arc<Mutex<sampler::Stats>>) -> Self {
        Self {
            stats,
            mount: None,
            current: None,
            cache: HashMap::new(),
            job: None,
            confirm: None,
            deleting: None,
            error: None,
        }
    }

    fn delete(&mut self, ctx: &egui::Context, entry: Entry) {
        self.error = None;
        let result = Arc::new(Mutex::new(None));
        let (thread_result, path, ctx) = (Arc::clone(&result), entry.path.clone(), ctx.clone());
        std::thread::spawn(move || {
            *thread_result.lock().unwrap() = Some(dirsize::delete(&path));
            ctx.request_repaint();
        });
        self.deleting = Some((entry, result));
    }

    /// Applies a finished delete to the cached sizes.
    fn collect_delete(&mut self, ctx: &egui::Context) {
        let Some((_, result)) = &self.deleting else {
            return;
        };
        let Some(outcome) = result.lock().unwrap().take() else {
            return;
        };
        let (entry, _) = self.deleting.take().unwrap();
        match outcome {
            Ok(()) => forget_deleted(&mut self.cache, &entry),
            Err(e) => {
                self.error = Some(format!("Couldn't delete everything: {e}"));
                // Maybe partly deleted, so sizes here and above are unknown: drop them and rescan.
                self.cache
                    .retain(|dir, _| !entry.path.starts_with(dir) && !dir.starts_with(&entry.path));
                if let Some(dir) = self.current.clone() {
                    self.start(ctx, dir);
                }
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context, dir: PathBuf) {
        let progress = Arc::new(Progress::default());
        let result = Arc::new(Mutex::new(None));
        let (thread_progress, thread_result, thread_dir, ctx) = (
            Arc::clone(&progress),
            Arc::clone(&result),
            dir.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let outcome = dirsize::scan(&thread_dir, &thread_progress)
                .map_err(|e| format!("Couldn't read {}: {e}", thread_dir.display()));
            *thread_result.lock().unwrap() = Some(outcome);
            ctx.request_repaint();
        });
        self.current = Some(dir.clone());
        self.job = Some(Job {
            dir,
            progress,
            result,
        });
    }

    /// Shows `dir`, scanning it unless it's already been scanned.
    fn open(&mut self, ctx: &egui::Context, dir: PathBuf) {
        self.error = None;
        if self.cache.contains_key(&dir) {
            self.current = Some(dir);
        } else {
            self.start(ctx, dir);
        }
    }

    /// Moves a finished scan into the cache.
    fn collect(&mut self) {
        let Some(job) = &self.job else { return };
        let Some(outcome) = job.result.lock().unwrap().take() else {
            return;
        };
        let job = self.job.take().unwrap();
        match outcome {
            Ok(Some(level)) => {
                self.cache.insert(job.dir, Ok(level));
            }
            // Cancelled: back to wherever we were, or nothing.
            Ok(None) => {
                if self.current.as_ref() == Some(&job.dir) && !self.cache.contains_key(&job.dir) {
                    self.current = job
                        .dir
                        .parent()
                        .filter(|p| self.cache.contains_key(*p))
                        .map(Path::to_path_buf);
                }
            }
            Err(message) => {
                self.cache.insert(job.dir, Err(message));
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.collect();
        self.collect_delete(ui.ctx());
        let mounts = self.mounts();
        if self
            .mount
            .as_ref()
            .is_none_or(|m| !mounts.iter().any(|(p, _)| p == m))
        {
            // Default to the root filesystem, else whatever is first.
            self.mount = mounts
                .iter()
                .find(|(p, _)| p == Path::new("/"))
                .or(mounts.first())
                .map(|(p, _)| p.clone());
            self.current = None;
        }
        let scanning = self.job.is_some();
        let busy = scanning || self.deleting.is_some();
        let mut action = None;
        let mut rescan = false;

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                let selected = self.mount.as_ref().map_or_else(String::new, |m| m.display().to_string());
                ui.add_enabled_ui(!busy, |ui| {
                    egui::ComboBox::from_id_salt("disk_space_mount").selected_text(selected).show_ui(ui, |ui| {
                        for (path, label) in &mounts {
                            if ui.selectable_label(self.mount.as_ref() == Some(path), label).clicked() {
                                self.mount = Some(path.clone());
                                self.current = None;
                            }
                        }
                    });
                });
                if let Some(mount) = &self.mount
                    && let Ok(fs) = rustix::fs::statvfs(mount.as_path())
                {
                    let (free, size) = (fs.f_bavail * fs.f_frsize, fs.f_blocks * fs.f_frsize);
                    ui.weak(format!("{} free of {}", format_bytes(free), format_bytes(size)));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(job) = &self.job {
                        if ui.button("Cancel").clicked() {
                            job.progress.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.weak(format!(
                            "{} files, {}",
                            job.progress.files.load(Ordering::Relaxed),
                            format_bytes(job.progress.bytes.load(Ordering::Relaxed))
                        ));
                        ui.spinner();
                    } else if let Some((entry, _)) = &self.deleting {
                        ui.weak(format!("Deleting {}…", entry.name));
                        ui.spinner();
                    } else if self.mount.is_some() {
                        let label = if self.current.is_some() { "Rescan" } else { "Scan" };
                        rescan = ui.button(label).on_hover_text("Size everything in this folder").clicked();
                    }
                });
            });
            ui.add_space(4.0);

            let (Some(mount), Some(current)) = (self.mount.clone(), self.current.clone()) else {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| ui.weak("Pick a disk and click Scan to see what takes up the space."));
                return;
            };
            if let Some(target) = breadcrumb(ui, &mount, &current, busy) {
                action = Some(Action::Open(target));
            }
            ui.add_space(4.0);
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            match self.cache.get(&current) {
                _ if scanning => {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| ui.weak(format!("Scanning {}…", current.display())));
                }
                None => {}
                Some(Err(message)) => {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                Some(Ok(level)) => {
                    let mut summary = format!("{} in {} items", format_bytes(level.total), level.entries.len());
                    if level.unreadable > 0 {
                        summary += &format!(
                            " · {} folders couldn't be read (permissions), so their size is missing",
                            level.unreadable
                        );
                    }
                    ui.weak(summary);
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!busy, |ui| {
                        if let Some(a) = table(ui, level) {
                            action = Some(a);
                        }
                    });
                }
            }
        });

        if let Some(entry) = &self.confirm {
            match confirm_delete(ui.ctx(), entry) {
                Some(true) => {
                    let entry = self.confirm.take().unwrap();
                    self.delete(ui.ctx(), entry);
                }
                Some(false) => self.confirm = None,
                None => {}
            }
        }

        if scanning {
            // Progress counters change without anything else asking for a repaint.
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if !busy {
            match action {
                Some(Action::Open(dir)) => self.open(ui.ctx(), dir),
                Some(Action::Delete(entry)) => self.confirm = Some(entry),
                None if rescan => {
                    let dir = self.current.clone().or_else(|| self.mount.clone()).unwrap();
                    self.start(ui.ctx(), dir);
                }
                None => {}
            }
        }
    }

    /// Mount points of the physical disks, with a label naming the disk.
    fn mounts(&self) -> Vec<(PathBuf, String)> {
        let stats = self.stats.lock().unwrap();
        stats
            .disk
            .disks
            .iter()
            .enumerate()
            .flat_map(|(i, d)| {
                d.info.mounts.iter().map(move |m| {
                    let model = if d.info.model.is_empty() {
                        d.info.kind
                    } else {
                        d.info.model.as_str()
                    };
                    (PathBuf::from(m), format!("{m}  —  Disk {i}, {model}"))
                })
            })
            .collect()
    }
}

/// Asks before deleting; Some(true) to delete, Some(false) when cancelled, None while open.
fn confirm_delete(ctx: &egui::Context, e: &Entry) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::unique("confirm_delete")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading(format!("Delete {}?", e.name));
        ui.add_space(8.0);
        ui.monospace(e.path.display().to_string());
        ui.add_space(4.0);
        let what = if e.is_dir {
            format!("{} in {} files", format_bytes(e.size), e.files)
        } else {
            format_bytes(e.size)
        };
        ui.label(format!(
            "{what} will be deleted permanently. It doesn't go to the Trash and can't be undone."
        ));
        ui.add_space(12.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Cancel").clicked() {
                answer = Some(false);
            }
            let delete = egui::RichText::new("Delete").color(ui.visuals().error_fg_color);
            if ui.button(delete).clicked() {
                answer = Some(true);
            }
        });
    });
    // Escape or a click outside cancels.
    if modal.should_close() {
        answer.get_or_insert(false);
    }
    answer
}

/// Updates the cache after `gone` was deleted: drops it and anything scanned inside it, and
/// subtracts its size from every cached folder above, so going back up shows the space freed.
fn forget_deleted(cache: &mut Cache, gone: &Entry) {
    cache.retain(|dir, _| !dir.starts_with(&gone.path));
    for (dir, level) in cache.iter_mut() {
        let Ok(level) = level else { continue };
        if !gone.path.starts_with(dir) {
            continue;
        }
        let Some(i) = level
            .entries
            .iter()
            .position(|e| gone.path.starts_with(&e.path))
        else {
            continue;
        };
        level.total = level.total.saturating_sub(gone.size);
        if level.entries[i].path == gone.path {
            level.entries.remove(i);
        } else {
            let e = &mut level.entries[i];
            e.size = e.size.saturating_sub(gone.size);
            e.files = e.files.saturating_sub(gone.files);
            dirsize::biggest_first(&mut level.entries);
        }
    }
}

/// Up button and clickable path from the mount point down; never goes above the mount.
fn breadcrumb(ui: &mut egui::Ui, mount: &Path, current: &Path, busy: bool) -> Option<PathBuf> {
    let mut target = None;
    ui.add_enabled_ui(!busy, |ui| {
        ui.horizontal(|ui| {
            let parent = current.parent().filter(|_| current != mount);
            if ui
                .add_enabled(parent.is_some(), egui::Button::new("⏶ Up"))
                .clicked()
            {
                target = parent.map(Path::to_path_buf);
            }
            let mut path = mount.to_path_buf();
            if ui.link(mount.display().to_string()).clicked() {
                target = Some(path.clone());
            }
            if let Ok(rest) = current.strip_prefix(mount) {
                for part in rest.components() {
                    // No separator after a mount that already ends in one ("/").
                    if !path.as_os_str().as_encoded_bytes().ends_with(b"/") {
                        ui.weak("/");
                    }
                    path.push(part);
                    if ui.link(part.as_os_str().to_string_lossy()).clicked() {
                        target = Some(path.clone());
                    }
                }
            }
        });
    });
    target
}

/// The folder's entries; returns a folder the user clicked to open, or one to delete.
fn table(ui: &mut egui::Ui, level: &Level) -> Option<Action> {
    let mut action = None;
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    let bar_color = ui.visuals().selection.bg_fill;
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .sense(Sense::click())
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::remainder().at_least(200.0).clip(true))
        .column(Column::initial(100.0).at_least(70.0))
        .column(Column::initial(160.0).at_least(80.0))
        .column(Column::initial(100.0).at_least(60.0))
        .column(Column::initial(140.0).at_least(90.0))
        .header(24.0, |mut header| {
            for (label, right) in [
                ("Name", false),
                ("Size", true),
                ("Share", false),
                ("Files", true),
                ("Modified", false),
            ] {
                header.col(|ui| {
                    let response = if right {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.strong(label))
                            .inner
                    } else {
                        ui.strong(label)
                    };
                    if label == "Size" {
                        response.on_hover_text(
                            "Space used on disk, including everything inside, like du",
                        );
                    } else if label == "Modified" {
                        response
                            .on_hover_text("For a folder: the newest change to anything inside it");
                    }
                });
            }
        })
        .body(|body| {
            body.rows(row_height, level.entries.len(), |mut row| {
                let e = &level.entries[row.index()];
                row.col(|ui| {
                    let name = if e.is_dir {
                        format!("{}/", e.name)
                    } else {
                        e.name.clone()
                    };
                    if e.other_fs {
                        ui.weak(name).on_hover_text(
                            "Another filesystem is mounted here; pick it from the list",
                        );
                    } else if e.is_dir {
                        ui.strong(name);
                    } else {
                        ui.label(name);
                    }
                });
                row.col(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(format_bytes(e.size))
                    });
                });
                row.col(|ui| {
                    let share = if level.total > 0 {
                        e.size as f32 / level.total as f32
                    } else {
                        0.0
                    };
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
                    let bar =
                        Rect::from_min_size(rect.min, vec2(rect.width() * share, rect.height()));
                    ui.painter().rect_filled(bar, 2.0, bar_color);
                    ui.painter().rect_stroke(
                        rect,
                        2.0,
                        egui::Stroke::new(1.0, bar_color),
                        egui::StrokeKind::Inside,
                    );
                });
                row.col(|ui| {
                    if e.is_dir {
                        let files = if e.other_fs {
                            "mounted".to_owned()
                        } else {
                            e.files.to_string()
                        };
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.weak(files));
                    }
                });
                row.col(|ui| {
                    ui.weak(local_time(e.modified));
                });

                let response = row.response();
                if response.clicked() && e.is_dir && !e.other_fs {
                    action = Some(Action::Open(e.path.clone()));
                }
                response.context_menu(|ui| {
                    if ui.button("Open in file explorer").clicked() {
                        launch::show_in_file_manager(e.path.clone());
                    }
                    let folder = if e.is_dir {
                        Some(e.path.as_path())
                    } else {
                        e.path.parent()
                    };
                    if let Some(folder) = folder
                        && ui.button("Open in terminal").clicked()
                    {
                        let _ = launch::open_terminal(folder);
                    }
                    if !e.other_fs {
                        ui.separator();
                        if ui.button("Delete…").clicked() {
                            action = Some(Action::Delete(e.clone()));
                        }
                    }
                });
            });
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64, files: u64) -> Entry {
        let path = PathBuf::from(path);
        Entry {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            is_dir: files != 1,
            size,
            files,
            other_fs: false,
            modified: 0,
            path,
        }
    }

    fn level(entries: Vec<Entry>) -> Result<Level, String> {
        Ok(Level {
            total: entries.iter().map(|e| e.size).sum(),
            entries,
            unreadable: 0,
        })
    }

    #[test]
    fn delete_updates_every_cached_folder_above() {
        let mut cache = Cache::new();
        cache.insert(
            "/a".into(),
            level(vec![entry("/a/b", 100, 3), entry("/a/c", 70, 5)]),
        );
        cache.insert(
            "/a/b".into(),
            level(vec![entry("/a/b/x", 60, 1), entry("/a/b/y", 40, 2)]),
        );
        cache.insert("/a/b/y".into(), level(vec![entry("/a/b/y/z", 40, 2)]));
        cache.insert("/a/bb".into(), level(vec![entry("/a/bb/q", 5, 1)]));

        forget_deleted(&mut cache, &entry("/a/b/y", 40, 2));

        assert!(
            !cache.contains_key(Path::new("/a/b/y")),
            "the deleted folder's own scan is dropped"
        );
        let b = cache[Path::new("/a/b")].as_ref().unwrap();
        assert_eq!(
            (b.total, b.entries.len()),
            (60, 1),
            "removed from its folder"
        );
        let a = cache[Path::new("/a")].as_ref().unwrap();
        assert_eq!(a.total, 130);
        let names: Vec<_> = a
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.size, e.files))
            .collect();
        assert_eq!(names, [("c", 70, 5), ("b", 60, 1)], "shrunk and re-sorted");
        assert_eq!(
            cache[Path::new("/a/bb")].as_ref().unwrap().total,
            5,
            "a sibling with a shared prefix is untouched"
        );
    }
}
