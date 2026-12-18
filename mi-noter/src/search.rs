//! Find in Files: searches the files in a folder on worker threads and streams the matches
//! back, file by file, while the search runs. Cancellable at any time.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;
use mi_kit::widgets::icon;
use regex::bytes::Regex;

use crate::find::Query;

/// Bigger files are skipped (counted as skipped).
const MAX_FILE: u64 = 256 * 1024 * 1024;
/// The search stops after this many matches.
const MAX_MATCHES: usize = 100_000;
/// Longer lines are shown cut around their first match.
const MAX_SHOWN: usize = 300;

/// The lines of one file that match.
pub struct FileHits {
    pub path: PathBuf,
    pub hits: Vec<Hit>,
}

/// One matching line.
pub struct Hit {
    /// 0-based.
    pub line: usize,
    /// The line as shown: cut to about `MAX_SHOWN` chars around the first match.
    pub text: String,
    /// Chars of the line cut off before `text`.
    pub cut: usize,
    /// The matches, as char ranges of the whole line.
    pub ranges: Vec<Range<usize>>,
}

#[derive(Default)]
pub struct Progress {
    pub files: AtomicUsize,
    pub matches: AtomicUsize,
    /// Binary, too big or unreadable.
    pub skipped: AtomicUsize,
}

pub struct Search {
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    rx: Receiver<FileHits>,
    pub progress: Arc<Progress>,
}

/// Which files to search.
pub struct Files {
    pub root: PathBuf,
    /// File name globs; all files when empty.
    pub globs: Vec<String>,
    /// Folder levels to search: 1 is only `root` itself, 2 also its subfolders…; 0 is all.
    pub depth: usize,
}

impl Search {
    /// Searches `files`. Hidden folders and symlinked folders are skipped.
    pub fn start(ctx: &egui::Context, files: Files, re: Regex) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let (out, rx) = channel();
        let (cancel2, done2, progress2, ctx) = (
            Arc::clone(&cancel),
            Arc::clone(&done),
            Arc::clone(&progress),
            ctx.clone(),
        );
        thread::spawn(move || {
            run(&files, &re, &out, &cancel2, &progress2, &ctx);
            done2.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        Self {
            cancel,
            done,
            rx,
            progress,
        }
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }

    /// Results that arrived since the last call.
    pub fn new_results(&self) -> impl Iterator<Item = FileHits> + '_ {
        self.rx.try_iter()
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One thread walks the folder, the others (one per core) read and search the files it finds.
fn run(
    files: &Files,
    re: &Regex,
    out: &Sender<FileHits>,
    cancel: &AtomicBool,
    progress: &Progress,
    ctx: &egui::Context,
) {
    let workers = thread::available_parallelism().map_or(4, |n| n.get());
    let (paths_tx, paths_rx) = sync_channel(1024);
    let paths_rx = Mutex::new(paths_rx);
    thread::scope(|s| {
        s.spawn(move || walk(files, &paths_tx, cancel));
        for _ in 0..workers {
            let (out, paths_rx) = (out.clone(), &paths_rx);
            s.spawn(move || {
                loop {
                    // The lock is held only while taking a path, not while searching.
                    let Ok(path) = paths_rx.lock().unwrap().recv() else {
                        return;
                    };
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(hits) = search_file(&path, re, progress, cancel)
                        && !hits.is_empty()
                    {
                        if out.send(FileHits { path, hits }).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
            });
        }
    });
}

fn walk(files: &Files, paths: &SyncSender<PathBuf>, cancel: &AtomicBool) {
    let globs = &files.globs;
    // Each folder with its level: the root is 1.
    let mut folders = vec![(files.root.clone(), 1)];
    while let Some((folder, level)) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        // Sorted, so results come roughly in path order (workers finish files out of order).
        entries.sort_by_key(|e| e.file_name());
        for entry in entries.into_iter().rev() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let name = entry.file_name();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                // Not followed when symlinked: `file_type` doesn't follow links, so no loops.
                let deeper_allowed = files.depth == 0 || level < files.depth;
                if deeper_allowed && !name.as_encoded_bytes().starts_with(b".") {
                    folders.push((path, level + 1));
                }
            } else if (kind.is_file() || (kind.is_symlink() && path.is_file()))
                && (globs.is_empty()
                    || globs.iter().any(|g| glob_match(g, &name.to_string_lossy())))
                && paths.send(path).is_err()
            {
                return;
            }
        }
    }
}

/// The matching lines of a file; None when it's skipped (binary, too big, unreadable).
fn search_file(
    path: &Path,
    re: &Regex,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Option<Vec<Hit>> {
    let skip = || {
        progress.skipped.fetch_add(1, Ordering::Relaxed);
        None
    };
    if fs::metadata(path).map_or(true, |m| m.len() > MAX_FILE) {
        return skip();
    }
    let Ok(bytes) = fs::read(path) else {
        return skip();
    };
    // Like git: a NUL in the first 8000 bytes means binary.
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return skip();
    }
    progress.files.fetch_add(1, Ordering::Relaxed);
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let hits = find_lines(re, text);
    let matches: usize = hits.iter().map(|h| h.ranges.len()).sum();
    if progress.matches.fetch_add(matches, Ordering::Relaxed) + matches >= MAX_MATCHES {
        cancel.store(true, Ordering::Relaxed);
    }
    Some(hits)
}

/// The lines of `text` with matches, in char positions as the editor counts them (invalid
/// UTF-8 decoded like `files::decode`, a line's trailing '\r' left out).
fn find_lines(re: &Regex, text: &[u8]) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    // The line the scan is at, and where it starts.
    let (mut line, mut line_start) = (0, 0);
    // The current line's bytes and its matches as byte ranges, until it's finished.
    let mut current: Option<(usize, usize, Vec<Range<usize>>)> = None;
    let finish = |current: Option<(usize, usize, Vec<Range<usize>>)>, hits: &mut Vec<Hit>| {
        if let Some((line, start, ranges)) = current {
            hits.push(make_hit(text, line, start, &ranges));
        }
    };
    for m in re.find_iter(text).filter(|m| !m.is_empty()) {
        let newlines = text[line_start..m.start()]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        if newlines > 0 {
            line += newlines;
            line_start = text[..m.start()]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1);
        }
        match &mut current {
            Some((l, _, ranges)) if *l == line => ranges.push(m.range()),
            _ => {
                finish(current.take(), &mut hits);
                current = Some((line, line_start, vec![m.range()]));
            }
        }
    }
    finish(current, &mut hits);
    hits
}

fn make_hit(text: &[u8], line: usize, start: usize, ranges: &[Range<usize>]) -> Hit {
    let end = text[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(text.len(), |i| start + i);
    let bytes = &text[start..end];
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let chars = |b: &[u8]| String::from_utf8_lossy(b).chars().count();
    // A match running past the line (a regex with \n) is shown up to the line's end.
    let ranges: Vec<Range<usize>> = ranges
        .iter()
        .map(|r| {
            let (a, b) = (
                (r.start - start).min(bytes.len()),
                (r.end - start).min(bytes.len()),
            );
            chars(&bytes[..a])..chars(&bytes[..b])
        })
        .collect();
    let full = String::from_utf8_lossy(bytes);
    let len = full.chars().count();
    let cut = if len > MAX_SHOWN {
        ranges[0]
            .start
            .saturating_sub(MAX_SHOWN / 3)
            .min(len - MAX_SHOWN)
    } else {
        0
    };
    Hit {
        line,
        text: full.chars().skip(cut).take(MAX_SHOWN).collect(),
        cut,
        ranges,
    }
}

/// File name globs: `*` any run of chars, `?` one char; everything else literal.
fn glob_match(glob: &str, name: &str) -> bool {
    let (g, n): (Vec<char>, Vec<char>) = (glob.chars().collect(), name.chars().collect());
    let (mut gi, mut ni) = (0, 0);
    // Where to retry after the last `*`: the glob position after it, and the name position.
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        match g.get(gi) {
            Some('*') => {
                star = Some((gi + 1, ni));
                gi += 1;
            }
            Some(&c) if c == '?' || c == n[ni] => {
                gi += 1;
                ni += 1;
            }
            _ => match star {
                Some((after, at)) => {
                    gi = after;
                    ni = at + 1;
                    star = Some((after, at + 1));
                }
                None => return false,
            },
        }
    }
    g[gi..].iter().all(|&c| c == '*')
}

/// What the panel asks the app to do.
pub enum Action {
    None,
    PickFolder,
    /// Open the file and select the match: 0-based line, char range in the line.
    Open(PathBuf, usize, Range<usize>),
    Close,
}

#[derive(Default)]
pub struct FindInFiles {
    pub open: bool,
    query: Query,
    pub folder: String,
    filter: String,
    /// Folder levels to search, 0 for all.
    depth: usize,
    focus: bool,
    error: Option<String>,
    search: Option<Search>,
    /// The folder the results are for, to show paths relative to it.
    root: PathBuf,
    results: Vec<FileHits>,
    /// The list's rows: (file, None) for a file's heading, (file, Some(hit)) for a line; a
    /// collapsed file has only its heading.
    rows: Vec<(usize, Option<usize>)>,
    /// Per file in `results`: its lines are hidden.
    collapsed: Vec<bool>,
}

impl FindInFiles {
    /// Opens the panel with the query field focused; a one-line `selection` becomes the query.
    pub fn show(&mut self, default_folder: Option<&Path>, selection: &str) {
        self.open = true;
        self.focus = true;
        if !selection.is_empty() && !selection.contains('\n') {
            self.query.text = selection.to_owned();
        }
        if self.folder.is_empty()
            && let Some(folder) = default_folder
        {
            self.folder = folder.display().to_string();
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.search = None;
        self.results.clear();
        self.rows.clear();
        self.collapsed.clear();
        self.error = None;
        let root = PathBuf::from(self.folder.trim());
        if !root.is_dir() {
            self.error = Some("Not a folder".to_owned());
            return;
        }
        let re = match self.query.build_bytes() {
            Ok(re) => re,
            Err(e) => {
                self.error = Some(
                    e.to_string()
                        .lines()
                        .last()
                        .unwrap_or("Invalid pattern")
                        .trim()
                        .to_owned(),
                );
                return;
            }
        };
        let globs = self
            .filter
            .split([',', ';', ' '])
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_owned)
            .collect();
        self.root = root.clone();
        let files = Files {
            root,
            globs,
            depth: self.depth,
        };
        self.search = Some(Search::start(ctx, files, re));
    }

    fn take_results(&mut self) {
        let Some(search) = &self.search else { return };
        for file in search.new_results() {
            let index = self.results.len();
            self.rows.push((index, None));
            self.rows
                .extend((0..file.hits.len()).map(|h| (index, Some(h))));
            self.results.push(file);
            self.collapsed.push(false);
        }
    }

    /// Hides or shows the lines of file `f` (an index in `results`).
    fn toggle(&mut self, f: usize) {
        // Rows are in file order: its heading, then its lines if shown.
        let at = self.rows.partition_point(|&(file, _)| file < f) + 1;
        let n = self.results[f].hits.len();
        if self.collapsed[f] {
            self.rows.splice(at..at, (0..n).map(|h| (f, Some(h))));
        } else {
            self.rows.drain(at..at + n);
        }
        self.collapsed[f] = !self.collapsed[f];
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Action {
        self.take_results();
        let mut action = Action::None;
        let mut start = false;
        ui.horizontal(|ui| {
            let query = ui.add(
                egui::TextEdit::singleline(&mut self.query.text)
                    .hint_text("Find in files")
                    .desired_width(200.0),
            );
            if std::mem::take(&mut self.focus) {
                query.request_focus();
            }
            for (on, label, hint) in [
                (&mut self.query.case, "Aa", "Match case"),
                (&mut self.query.whole_word, "W", "Whole word"),
                (&mut self.query.regex, ".*", "Regular expression"),
            ] {
                if ui
                    .add(crate::toggle_button(ui, *on, label))
                    .on_hover_text(hint)
                    .clicked()
                {
                    *on = !*on;
                }
            }
            ui.label("in");
            // The folder takes what's left after the controls to its right (Browse…, Depth,
            // the filter, Search and ✕: about 470 points), so the row fits narrow windows.
            let folder_width = (ui.available_width() - 470.0).clamp(120.0, 400.0);
            let folder = ui.add(
                egui::TextEdit::singleline(&mut self.folder)
                    .hint_text("Folder")
                    .desired_width(folder_width),
            );
            if ui.button("Browse…").clicked() {
                action = Action::PickFolder;
            }
            ui.label("Depth");
            ui.add(
                egui::DragValue::new(&mut self.depth)
                    .range(0..=99)
                    .speed(0.05)
                    .custom_formatter(|n, _| if n == 0.0 { "∞".into() } else { n.to_string() })
                    .custom_parser(|s| match s.trim() {
                        "" | "∞" => Some(0.0),
                        s => s.parse().ok(),
                    }),
            )
            .on_hover_text("Folder levels to search: 1 = only this folder, 2 = also its subfolders, ∞ (0) = all");
            let filter = ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Files, e.g. *.rs, *.toml")
                    .desired_width(160.0),
            );
            let entered = [&query, &folder, &filter]
                .iter()
                .any(|f| f.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            let running = self.search.as_ref().is_some_and(|s| !s.is_done());
            if running {
                if ui.button("Stop").clicked() {
                    self.search.as_ref().map(Search::stop);
                }
            } else if (ui.button("Search").clicked() || entered) && !self.query.text.is_empty() {
                start = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Close").clicked() {
                    action = Action::Close;
                }
            });
        });
        if start {
            self.start(ui.ctx());
        }
        ui.horizontal(|ui| {
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if let Some(search) = &self.search {
                let p = &search.progress;
                let (files, matches, skipped) = (
                    p.files.load(Ordering::Relaxed),
                    p.matches.load(Ordering::Relaxed),
                    p.skipped.load(Ordering::Relaxed),
                );
                if !search.is_done() {
                    ui.spinner();
                }
                let mut text = format!(
                    "{matches} matches in {} of {files} files",
                    self.results.len()
                );
                if skipped > 0 {
                    text += &format!(", {skipped} skipped (binary or too big)");
                }
                if matches >= MAX_MATCHES {
                    text += &format!(" (stopped at {MAX_MATCHES})");
                }
                ui.weak(text);
            }
        });
        ui.separator();
        if let Some(open) = self.results_list(ui) {
            action = open;
        }
        action
    }

    /// The results, only the rows on screen drawn. A click asks to open that match.
    fn results_list(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y;
        let mut clicked = None;
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let body = egui::TextStyle::Body.resolve(ui.style());
        let (text_color, weak) = (ui.visuals().text_color(), ui.visuals().weak_text_color());
        let match_bg = ui.visuals().warn_fg_color.gamma_multiply(0.3);
        let char_w = ui.ctx().fonts_mut(|f| f.glyph_width(&mono, ' '));
        // Columns for the line's text, after the line number ("    42  ").
        let cols = ((ui.available_width() / char_w) as usize).saturating_sub(8);
        let mut toggle = None;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(
            ui,
            row_h,
            self.rows.len(),
            |ui, range| {
                for &(f, hit) in &self.rows[range] {
                    let file = &self.results[f];
                    match hit {
                        None => {
                            let rel = file.path.strip_prefix(&self.root).unwrap_or(&file.path);
                            let mut job = egui::text::LayoutJob::default();
                            let format = |color| egui::TextFormat::simple(body.clone(), color);
                            let sign = match self.collapsed[f] {
                                true => icon::PLUS_SQUARE,
                                false => icon::MINUS_SQUARE,
                            };
                            job.append(&format!("{sign} "), 0.0, format(weak));
                            job.append(&rel.display().to_string(), 0.0, format(text_color));
                            job.append(&format!("  {}", file.hits.len()), 0.0, format(weak));
                            let label =
                                egui::Label::new(job).truncate().sense(egui::Sense::click());
                            let response = ui.add(label);
                            if response.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if response.clicked() {
                                toggle = Some(f);
                            }
                        }
                        Some(h) => {
                            let hit = &file.hits[h];
                            let job = hit_job(hit, cols, &mono, text_color, weak, match_bg);
                            let label =
                                egui::Label::new(job).truncate().sense(egui::Sense::click());
                            let response = ui.add(label);
                            if response.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if response.clicked() {
                                let first = hit.ranges[0].clone();
                                clicked = Some(Action::Open(file.path.clone(), hit.line, first));
                            }
                        }
                    }
                }
            },
        );
        if let Some(f) = toggle {
            self.toggle(f);
        }
        clicked
    }
}

/// How many chars of `hit.text` to leave out at its start, so that the first match fits in
/// `cols` columns: none if it fits already, else enough to show it with a third of the
/// columns of the line before it.
fn skip_to_match(hit: &Hit, cols: usize) -> usize {
    let first = &hit.ranges[0];
    let (start, end) = (first.start - hit.cut, first.end - hit.cut);
    if end < cols {
        0
    } else {
        start.saturating_sub(cols / 3)
    }
}

/// "  42  the line" with the matches highlighted, shifted so the first match is within the
/// `cols` columns the text gets; "…" marks a line shown from its middle.
fn hit_job(
    hit: &Hit,
    cols: usize,
    font: &egui::FontId,
    color: egui::Color32,
    weak: egui::Color32,
    match_bg: egui::Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let plain = egui::TextFormat::simple(font.clone(), color);
    job.append(
        &format!("{:>6}  ", hit.line + 1),
        0.0,
        egui::TextFormat::simple(font.clone(), weak),
    );
    let chars: Vec<char> = hit.text.chars().collect();
    let skip = skip_to_match(hit, cols);
    if hit.cut + skip > 0 {
        job.append("…", 0.0, egui::TextFormat::simple(font.clone(), weak));
    }
    let mut at = skip;
    for r in &hit.ranges {
        let (a, b) = (
            r.start.saturating_sub(hit.cut).min(chars.len()),
            r.end.saturating_sub(hit.cut).min(chars.len()),
        );
        if a < at || a >= b {
            continue;
        }
        job.append(&chars[at..a].iter().collect::<String>(), 0.0, plain.clone());
        let highlighted = egui::TextFormat {
            background: match_bg,
            ..plain.clone()
        };
        job.append(&chars[a..b].iter().collect::<String>(), 0.0, highlighted);
        at = b;
    }
    job.append(&chars[at..].iter().collect::<String>(), 0.0, plain);
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn re(text: &str) -> Regex {
        Query {
            text: text.into(),
            case: true,
            ..Query::default()
        }
        .build_bytes()
        .unwrap()
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "main.rs.bak"));
        assert!(glob_match("*.r?", "main.rs"));
        assert!(glob_match("Make*", "Makefile"));
        assert!(glob_match("*test*.txt", "a_test_b.txt"));
        assert!(!glob_match("*test*.txt", "a_test_b.md"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("a", "A"), "case-sensitive like the file system");
    }

    #[test]
    fn lines_and_char_columns_as_the_editor_counts_them() {
        let text = "one x\r\ntwo\r\néé x x\r\n".as_bytes();
        let hits = find_lines(&re("x"), text);
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].line, hits[0].ranges.len()), (0, 1));
        assert_eq!(hits[0].ranges[0], 4..5);
        assert_eq!(hits[1].line, 2);
        assert_eq!(hits[1].text, "éé x x", "no '\\r' at the end");
        assert_eq!(
            hits[1].ranges,
            [3..4, 5..6],
            "chars, not bytes, and both on one line"
        );
    }

    #[test]
    fn long_lines_are_cut_around_the_first_match() {
        let line = format!("{}needle{}", "a".repeat(1000), "b".repeat(1000));
        let hit = &find_lines(&re("needle"), line.as_bytes())[0];
        assert_eq!(hit.text.chars().count(), MAX_SHOWN);
        assert_eq!(hit.ranges[0], 1000..1006, "the real column, for opening it");
        let shown = &hit.text[hit.ranges[0].start - hit.cut..];
        assert!(shown.starts_with("needle"));
    }

    #[test]
    fn a_file_collapses_to_its_heading_and_expands_again() {
        let hits = |n: usize| FileHits {
            path: PathBuf::from("f"),
            hits: (0..n)
                .map(|line| Hit {
                    line,
                    text: String::new(),
                    cut: 0,
                    ranges: vec![Range { start: 0, end: 1 }],
                })
                .collect(),
        };
        let mut panel = FindInFiles::default();
        for n in [2, 3, 1] {
            panel.rows.push((panel.results.len(), None));
            panel
                .rows
                .extend((0..n).map(|h| (panel.results.len(), Some(h))));
            panel.results.push(hits(n));
            panel.collapsed.push(false);
        }
        let all = panel.rows.clone();
        panel.toggle(1);
        assert_eq!(
            panel.rows,
            [
                (0, None),
                (0, Some(0)),
                (0, Some(1)),
                (1, None),
                (2, None),
                (2, Some(0))
            ]
        );
        panel.toggle(0);
        assert_eq!(panel.rows, [(0, None), (1, None), (2, None), (2, Some(0))]);
        panel.toggle(1);
        panel.toggle(0);
        assert_eq!(panel.rows, all, "expanded again, in order");
    }

    #[test]
    fn a_match_beyond_the_panels_width_is_shifted_into_view() {
        let line = format!("{}needle", "a".repeat(200));
        let hit = &find_lines(&re("needle"), line.as_bytes())[0];
        assert_eq!(hit.cut, 0, "short enough to be kept whole");
        assert_eq!(skip_to_match(hit, 300), 0, "fits: shown from the start");
        let skip = skip_to_match(hit, 90);
        assert_eq!(skip, 200 - 30, "a third of the width before the match");
        assert!(206 - skip < 90, "the whole match is in view");
    }

    fn tree(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("mi-noter-search-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, text) in [
            ("a.rs", &b"fn needle() {}\n"[..]),
            ("sub/b.txt", b"no\nneedle here\n"),
            ("sub/c.rs", b"nothing\n"),
            (".git/d.rs", b"needle in a hidden folder\n"),
            ("e.bin", b"needle\0binary"),
            ("f.txt", b"\xEF\xBB\xBFneedle after a BOM\n"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        std::os::unix::fs::symlink(&root, root.join("sub/loop")).unwrap();
        root
    }

    fn search(
        root: &Path,
        globs: &[&str],
        depth: usize,
    ) -> (Vec<(String, usize, Range<usize>)>, usize) {
        let files = Files {
            root: root.to_path_buf(),
            globs: globs.iter().map(|g| g.to_string()).collect(),
            depth,
        };
        let s = Search::start(&egui::Context::default(), files, re("needle"));
        while !s.is_done() {
            thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut found: Vec<_> = s
            .new_results()
            .flat_map(|f| {
                let rel = f.path.strip_prefix(root).unwrap().display().to_string();
                f.hits
                    .into_iter()
                    .map(move |h| (rel.clone(), h.line, h.ranges[0].clone()))
            })
            .collect();
        found.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        (found, s.progress.skipped.load(Ordering::Relaxed))
    }

    #[test]
    fn searches_a_folder_skipping_hidden_binary_and_symlinked_folders() {
        let root = tree("all");
        let (found, skipped) = search(&root, &[], 0);
        assert_eq!(
            found,
            [
                ("a.rs".to_owned(), 0, 3..9),
                ("f.txt".to_owned(), 0, 0..6),
                ("sub/b.txt".to_owned(), 1, 0..6),
            ],
            "the BOM doesn't count as a column; .git, the binary and the loop are skipped"
        );
        assert_eq!(skipped, 1, "the binary file");
        let (found, _) = search(&root, &["*.rs"], 0);
        assert_eq!(found, [("a.rs".to_owned(), 0, 3..9)]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn depth_limits_the_folder_levels() {
        let root = tree("depth");
        fs::create_dir_all(root.join("sub/deeper")).unwrap();
        fs::write(root.join("sub/deeper/g.txt"), "needle\n").unwrap();
        let names = |depth| {
            let (found, _) = search(&root, &["*.txt"], depth);
            found.into_iter().map(|(name, ..)| name).collect::<Vec<_>>()
        };
        assert_eq!(names(1), ["f.txt"], "only the folder itself");
        assert_eq!(names(2), ["f.txt", "sub/b.txt"], "and its subfolders");
        assert_eq!(
            names(0),
            ["f.txt", "sub/b.txt", "sub/deeper/g.txt"],
            "0: all levels"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
