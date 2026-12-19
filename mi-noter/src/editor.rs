//! The editor widget. Only the visible lines are laid out and drawn, so the cost of a frame
//! doesn't grow with the size of the file. Handles keyboard, mouse, clipboard and IME input.
//!
//! Word wrap counts columns: the editor font is monospace, so a screen row holds a fixed
//! number of chars, and the rows of every line can be counted without laying them out.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, Event, EventFilter, FontId, Galley, Id, ImeEvent, Key, Pos2,
    Rect, Sense, Ui, pos2, text::CCursor, vec2,
};
use ropey::{Rope, RopeSlice};

use mi_kit::widgets::icon;

use crate::doc::{Doc, EditKind, Selection};
use crate::highlight::{Highlight, Span};

pub struct Style {
    pub font: FontId,
    pub tab_width: usize,
    pub insert_spaces: bool,
    /// Wrap long lines at the window's width.
    pub wrap: bool,
    /// Draw spaces, tabs and line endings (View > Show Whitespace).
    pub whitespace: bool,
}

/// Per-tab editor state that isn't part of the document.
#[derive(Default)]
pub struct View {
    /// IME composition in progress: drawn at the cursor, not part of the text yet.
    preedit: String,
    /// The x to aim for when moving up and down through shorter lines.
    preferred_x: Option<f32>,
    /// The widest line seen so far, in columns: the horizontal scroll range. It grows as wider
    /// lines come into view and doesn't shrink until the file is reopened.
    max_cols: usize,
    reveal_cursor: bool,
    /// Lines that fit on screen, for PgUp/PgDn (from the last frame).
    page_lines: usize,
    /// Click count (for double and triple clicks), time and position of the last press.
    clicks: (u32, f64, usize),
    pub highlight: Highlight,
    /// Screen rows of the lines while wrapping or folding.
    wrap: Option<Wrap>,
    /// The first lines of the folded blocks (see `fold_end`).
    folds: BTreeSet<usize>,
    /// The lines the folds hide, in order and apart: what `sync` keeps the rows of at zero.
    hidden: Vec<Range<usize>>,
    /// `folds` or `diff` changed since the last `sync`.
    folds_changed: bool,
    /// The number of lines at the last `sync`, to move the folds below an edit.
    n_lines: usize,
    /// The text version at the last `sync`.
    seen: u64,
    /// A compare pane's marks; such a pane doesn't wrap or fold, so its rows line up with
    /// the other pane's.
    diff: Option<Diff>,
    /// Scroll here on the next frame (to follow the other compare pane).
    pub scroll_to: Option<egui::Vec2>,
    /// Where it's scrolled to, as of the last frame.
    pub offset: egui::Vec2,
    /// The change bars, the text version they're of, and the diff working out newer ones.
    pub changes: Changes,
    changes_of: Option<u64>,
    changes_job: crate::compare::Latest<u64, Changes>,
}

/// What changed since the file was last read or saved, for the bars next to the line
/// numbers.
#[derive(Default)]
pub struct Changes {
    /// Lines added or changed, by line, with their bar's colour.
    pub lines: Vec<(Range<usize>, Color32)>,
    /// Lines were deleted before these (a line past the last one: at the end), in order.
    pub deleted: Vec<usize>,
}

/// How a compare pane marks its differences.
pub struct Diff {
    /// Empty rows before lines, so the same text on both sides lines up: (line, rows), by
    /// line. A line past the last one puts them after the text.
    pub pad: Vec<(usize, usize)>,
    /// Backgrounds of the lines that differ, by line.
    pub lines: Vec<(Range<usize>, Color32)>,
    /// Of the empty rows.
    pub filler: Color32,
}

/// Where each line starts on screen when long lines wrap at `cols` columns (or don't wrap,
/// `usize::MAX`, but some are folded away or it's a compare pane): `starts[i]` is the first
/// row of line `i`, and the last entry is the total. Hidden lines take no rows; a compare
/// pane's empty rows count with the line above them.
#[derive(Default)]
struct Wrap {
    cols: usize,
    tab_width: usize,
    /// Of each line, see [`width`]. They don't depend on `cols`, so a new window width only
    /// has to wrap the lines wider than it.
    widths: Vec<usize>,
    starts: Vec<usize>,
}

impl View {
    /// `max_cols`: the widest line, if known (measured when the file was read).
    pub fn new(max_cols: usize, highlight: Highlight) -> Self {
        Self {
            max_cols,
            highlight,
            ..Self::default()
        }
    }

    /// Turns this into a compare pane with these marks, or updates them.
    pub fn set_diff(&mut self, diff: Diff) {
        self.diff = Some(diff);
        self.folds_changed = true;
    }

    /// Scroll the cursor into view on the next frame.
    pub fn reveal(&mut self) {
        self.reveal_cursor = true;
        self.preferred_x = None;
    }

    /// The screen row `line` starts on.
    fn line_row(&self, line: usize) -> usize {
        self.wrap.as_ref().map_or(line, |w| w.starts[line])
    }

    fn total_rows(&self, n_lines: usize) -> usize {
        self.wrap
            .as_ref()
            .map_or(n_lines, |w| w.starts[w.starts.len() - 1])
    }

    /// The line on screen row `row` (the last one below the text), and the row within it.
    fn row_line(&self, row: usize, n_lines: usize) -> (usize, usize) {
        let line = match &self.wrap {
            None => row,
            // Below the text: the last row's line (not the hidden ones after it). Empty rows
            // of a compare pane go with the line above them (the first one's, above it).
            Some(w) => {
                let last_row = w.starts[w.starts.len() - 1].saturating_sub(1);
                w.starts
                    .partition_point(|&s| s <= row.min(last_row))
                    .saturating_sub(1)
            }
        }
        .min(n_lines - 1);
        (line, row.saturating_sub(self.line_row(line)))
    }

    fn is_hidden(&self, line: usize) -> bool {
        let i = self.hidden.partition_point(|r| r.end <= line);
        self.hidden.get(i).is_some_and(|r| r.start <= line)
    }
}

/// How far `line` (from the rope) is indented, in columns; None for a blank line.
fn indent_of(line: RopeSlice, tab_width: usize) -> Option<usize> {
    let mut col = 0;
    for c in line.chars() {
        match c {
            ' ' => col += 1,
            '\t' => col += tab_width - col % tab_width,
            '\n' => return None,
            _ => return Some(col),
        }
    }
    None
}

/// Whether the lines after `line` are indented further, so it can be folded.
fn foldable(rope: &Rope, line: usize, tab_width: usize) -> bool {
    let Some(base) = indent_of(rope.line(line), tab_width) else {
        return false;
    };
    (rope.lines_at(line + 1))
        .find_map(|l| indent_of(l, tab_width))
        .is_some_and(|next| next > base)
}

/// The last line a fold of `line` hides: the block of lines indented further than it (blank
/// lines inside it too, not after it). None if there's no such block.
fn fold_end(rope: &Rope, line: usize, tab_width: usize) -> Option<usize> {
    let base = indent_of(rope.line(line), tab_width)?;
    let mut end = None;
    for (i, l) in rope.lines_at(line + 1).enumerate() {
        match indent_of(l, tab_width) {
            None => {}
            Some(indent) if indent > base => end = Some(line + 1 + i),
            Some(_) => break,
        }
    }
    end
}

/// Recomputes `hidden` from `folds`, dropping folds that can't fold any more.
fn update_hidden(rope: &Rope, view: &mut View, tab_width: usize) {
    let mut hidden: Vec<Range<usize>> = Vec::new();
    view.folds.retain(|&line| {
        let end = (line < rope.len_lines())
            .then(|| fold_end(rope, line, tab_width))
            .flatten();
        let Some(end) = end else { return false };
        // A fold inside a folded block is hidden with it, and kept for when that one opens.
        if hidden.last().is_none_or(|last| line >= last.end) {
            hidden.push(line + 1..end + 1);
        }
        true
    });
    view.hidden = hidden;
}

/// Folds the block under `line` or opens it.
fn toggle_fold(doc: &mut Doc, view: &mut View, line: usize, tab_width: usize) {
    if !view.folds.remove(&line) {
        view.folds.insert(line);
    }
    folds_set(doc, view, tab_width);
}

/// After the folds changed: carets that are now hidden move to the end of the line whose
/// fold hides them (rather than opening it again).
fn folds_set(doc: &mut Doc, view: &mut View, tab_width: usize) {
    view.folds_changed = true;
    update_hidden(&doc.rope, view, tab_width);
    let rope = &doc.rope;
    let out = |at: usize| {
        let line = rope.char_to_line(at);
        let i = view.hidden.partition_point(|r| r.end <= line);
        let fold = view.hidden.get(i).filter(|r| r.start <= line)?.start - 1;
        Some(rope.line_to_char(fold) + line_text(rope, fold).len_chars())
    };
    let (sels, main) = all(doc);
    if sels.iter().any(|s| out(s.head).is_some()) {
        let mut moved: Vec<Selection> = (sels.into_iter())
            .map(|s| out(s.head).map_or(s, Selection::cursor))
            .collect();
        let main = moved.remove(main);
        doc.set_carets(main, moved);
    }
}

/// Every foldable block: its first line and its last (see `fold_end`), in order.
fn blocks(rope: &Rope, tab_width: usize) -> Vec<(usize, usize)> {
    (0..rope.len_lines())
        .filter(|&line| foldable(rope, line, tab_width))
        .filter_map(|line| Some((line, fold_end(rope, line, tab_width)?)))
        .collect()
}

/// Folds one level more, from the deepest: every open block on screen whose blocks inside
/// are all folded (or that has none).
pub fn fold_level(doc: &mut Doc, view: &mut View, tab_width: usize) {
    let blocks = blocks(&doc.rope, tab_width);
    let ready: Vec<usize> = (blocks.iter().enumerate())
        .filter(|(_, (line, _))| !view.folds.contains(line) && !view.is_hidden(*line))
        .filter(|(i, (_, end))| {
            let inner = blocks[i + 1..].iter().take_while(|(l, _)| l <= end);
            inner.clone().all(|(l, _)| view.folds.contains(l))
        })
        .map(|(_, (line, _))| *line)
        .collect();
    view.folds.extend(ready);
    folds_set(doc, view, tab_width);
}

/// Opens one level, from the outermost: the folds on screen. Folds inside them stay.
pub fn unfold_level(doc: &mut Doc, view: &mut View, tab_width: usize) {
    let shown: Vec<usize> = (view.folds.iter())
        .copied()
        .filter(|&line| !view.is_hidden(line))
        .collect();
    for line in shown {
        view.folds.remove(&line);
    }
    folds_set(doc, view, tab_width);
}

pub fn fold_all(doc: &mut Doc, view: &mut View, tab_width: usize) {
    view.folds = blocks(&doc.rope, tab_width)
        .into_iter()
        .map(|(line, _)| line)
        .collect();
    folds_set(doc, view, tab_width);
}

pub fn unfold_all(doc: &mut Doc, view: &mut View, tab_width: usize) {
    view.folds.clear();
    folds_set(doc, view, tab_width);
}

/// Catches up with changes to the text (from the editor or elsewhere: find bar, reload), to
/// the folds and to the wrap width. Runs before anything reads the rows, and after every edit.
fn sync(doc: &mut Doc, view: &mut View, cols: Option<usize>, tab_width: usize) {
    let changed = doc.changes_since(view.seen);
    view.seen = doc.version;
    let rope = &doc.rope;
    // The first changed line, and the first line after it that is unchanged: one whose line
    // break before it is in the unchanged tail.
    let changed = changed.map(|(from, tail)| {
        let len = rope.len_chars();
        let line = rope.char_to_line(from.min(len));
        (line, rope.char_to_line(len - tail.min(len)) + 1)
    });
    let mut hidden_changed = std::mem::take(&mut view.folds_changed);
    if let Some((line, unchanged)) = changed {
        view.highlight.invalidate_from(line);
        if !view.folds.is_empty() {
            // Folds above the change stay, folds of changed lines open, and the ones below
            // move with their lines.
            let delta = rope.len_lines() as isize - view.n_lines as isize;
            let unchanged_before = unchanged.saturating_add_signed(-delta);
            view.folds = (view.folds.iter())
                .filter_map(|&f| match f {
                    f if f < line => Some(f),
                    f if f >= unchanged_before => Some(f.saturating_add_signed(delta)),
                    _ => None,
                })
                .collect();
            hidden_changed = true;
        }
    }
    view.n_lines = rope.len_lines();
    if hidden_changed {
        update_hidden(rope, view, tab_width);
    }
    // A caret that ends up in a folded block (an arrow key, find, Go to line) opens it.
    if !view.hidden.is_empty() {
        let lines: Vec<usize> = (all(doc).0.iter())
            .map(|s| rope.char_to_line(s.head))
            .filter(|&l| view.is_hidden(l))
            .collect();
        if !lines.is_empty() {
            view.folds.retain(|&f| {
                let end = fold_end(rope, f, tab_width);
                !lines.iter().any(|&l| f < l && end.is_some_and(|e| l <= e))
            });
            update_hidden(rope, view, tab_width);
            hidden_changed = true;
        }
    }
    if cols.is_none() && view.folds.is_empty() && view.diff.is_none() {
        view.wrap = None;
        return;
    }
    let cols = cols.unwrap_or(usize::MAX);
    let hidden = &view.hidden;
    let pad: &[(usize, usize)] = view.diff.as_ref().map_or(&[], |d| &d.pad);
    let pad_before = |line: usize| {
        pad.binary_search_by_key(&line, |p| p.0)
            .map_or(0, |i| pad[i].1)
    };
    let rows = |width: usize, line: usize| {
        let i = hidden.partition_point(|r| r.end <= line);
        let text = if hidden.get(i).is_some_and(|r| r.start <= line) {
            0
        } else if width <= cols {
            1
        } else {
            rows_of(rope.line(line), cols, tab_width)
        };
        text + pad_before(line + 1)
    };
    let w = view.wrap.get_or_insert_with(Wrap::default);
    if hidden_changed {
        w.cols = 0;
    }
    if w.tab_width != tab_width || w.starts.is_empty() {
        w.tab_width = tab_width;
        w.widths = rope.lines().map(|l| width(l, tab_width)).collect();
        w.cols = 0;
    } else if let Some((line, unchanged)) = changed {
        // Lines above the change are as they were, the changed ones are measured again, and
        // the unchanged ones below keep their widths and row counts, shifted.
        let keep = w.widths.len() - (rope.len_lines() - unchanged);
        let fresh = rope.lines_at(line).take(unchanged - line);
        w.widths
            .splice(line..keep, fresh.map(|l| width(l, tab_width)));
        if w.cols == cols {
            let mut row = w.starts[line];
            let fresh: Vec<usize> = (line..unchanged)
                .map(|i| {
                    row += rows(w.widths[i], i);
                    row
                })
                .collect();
            let delta = row as isize - w.starts[keep] as isize;
            for s in &mut w.starts[keep + 1..] {
                *s = s.wrapping_add_signed(delta);
            }
            w.starts.splice(line + 1..=keep, fresh);
        }
    }
    if w.cols != cols {
        w.cols = cols;
        let first = pad_before(0);
        let mut row = first;
        let counted = w.widths.iter().enumerate().map(|(i, &width)| {
            row += rows(width, i);
            row
        });
        w.starts = std::iter::once(first).chain(counted).collect();
    }
}

/// Space between the line numbers and the text.
const PAD: f32 = 8.0;

/// The change bars' colours: lines added, changed, and where lines were deleted.
pub const ADDED: Color32 = Color32::from_rgb(80, 170, 80);
pub const CHANGED: Color32 = Color32::from_rgb(70, 130, 220);
const DELETED: Color32 = Color32::from_rgb(220, 80, 80);

/// `id` is the editor's (one for all tabs, so the focus stays when switching); `tab` keeps
/// each tab's scroll position apart.
pub fn show(
    ui: &mut Ui,
    id: Id,
    tab: u64,
    doc: &mut Doc,
    view: &mut View,
    style: &Style,
    matches: &[Range<usize>],
) {
    let font = &style.font;
    let (row_h, char_w) = ui
        .ctx()
        .fonts_mut(|f| (f.row_height(font), f.glyph_width(font, ' ')));
    // The line numbers, then a column for the fold markers.
    let marker_w = 1.5 * char_w;
    let gutter_w =
        |n_lines: usize| (n_lines.to_string().len().max(3) as f32 + 1.5) * char_w + marker_w;
    // One column spare for the cursor after a full row; a solid vertical scroll bar takes its
    // own space.
    let wrap = (style.wrap && view.diff.is_none()).then(|| {
        let bar = ui.spacing().scroll.allocated_width();
        let text_w = ui.available_width() - gutter_w(doc.rope.len_lines()) - PAD - bar;
        (text_w / char_w - 1.0).max(1.0) as usize
    });
    let metrics = Metrics {
        font: font.clone(),
        tab_width: style.tab_width,
        row_h,
        wrap,
    };
    sync(doc, view, wrap, style.tab_width);

    let focused = ui.memory(|m| m.has_focus(id));
    if focused {
        let filter = EventFilter {
            tab: true,
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
        for event in ui.input(|i| i.filtered_events(&filter)) {
            on_event(ui, doc, view, style, &metrics, &event);
            sync(doc, view, wrap, style.tab_width);
        }
    }

    // Only while there are unsaved changes, so saved files (and tailed logs) cost nothing.
    // A compare pane has its own marks; untitled text would be all new. Worked out on a
    // thread: typing in a huge file doesn't wait for it.
    if view.diff.is_some() || doc.path.is_none() || !doc.is_dirty() {
        view.changes = Changes::default();
        view.changes_of = None;
        // One still running compares with the text saved before.
        view.changes_job = Default::default();
    } else {
        if let Some((version, changes)) = view.changes_job.poll() {
            (view.changes, view.changes_of) = (changes, Some(version));
        }
        if view.changes_of != Some(doc.version) {
            let (base, now) = (doc.saved_text.clone(), doc.rope.clone());
            let work = move || crate::compare::changes(&base, &now);
            view.changes_job.start(doc.version, ui.ctx(), work);
        }
    }

    let n_lines = doc.rope.len_lines();
    let gutter_w = gutter_w(n_lines);

    let mut area = egui::ScrollArea::both()
        .id_salt(("editor", tab))
        .auto_shrink(false)
        // Bringing the cursor into view (find results, Go to line, paging) jumps instead of
        // egui's default animation. The mouse wheel keeps its own smooth scrolling.
        .animated(false);
    if let Some(offset) = view.scroll_to.take() {
        area = area.scroll_offset(offset);
    }
    let out = area.show_viewport(ui, |ui, viewport| {
        view.page_lines = ((viewport.height() / row_h) as usize).max(1);
        let total_rows = view.total_rows(n_lines);
        let width = match wrap {
            Some(_) => viewport.width(),
            // At least the view, so clicks right of or below the text still land.
            None => (gutter_w + PAD + (view.max_cols as f32 + 4.0) * char_w).max(viewport.width()),
        };
        let size = vec2(
            width,
            (total_rows as f32 * row_h + row_h).max(viewport.height()),
        );
        let rect = Rect::from_min_size(ui.max_rect().min, size);
        ui.allocate_rect(rect, Sense::hover());
        let response = ui.interact(rect, id, Sense::click_and_drag());
        let clip = ui.clip_rect();
        let text_origin = rect.min + vec2(gutter_w + PAD, 0.0);
        // The fold markers' column, and the space up to the text (none in a compare pane).
        let markers = match view.diff {
            Some(_) => 0.0..0.0,
            None => clip.min.x + gutter_w - marker_w..clip.min.x + gutter_w + PAD,
        };

        on_pointer(
            ui,
            doc,
            view,
            &metrics,
            &response,
            text_origin,
            clip,
            markers,
        );
        // A middle-click paste may have changed the text.
        sync(doc, view, wrap, style.tab_width);
        let n_lines = doc.rope.len_lines();

        let painter = ui.painter();
        let visuals = ui.visuals();
        painter.rect_filled(clip, 0.0, visuals.extreme_bg_color);

        let row_at = |y: f32| (y / row_h).max(0.0) as usize;
        let first = view.row_line(row_at(viewport.min.y), n_lines).0;
        let end = view.row_line(row_at(viewport.max.y), n_lines).0 + 1;
        let line_y = |view: &View, line: usize| rect.min.y + view.line_row(line) as f32 * row_h;
        view.highlight
            .prepare(ui.ctx(), &doc.rope, first..end, visuals.dark_mode);
        let (sels, main) = all(doc);
        let head_line = doc.rope.char_to_line(doc.sel.head);
        let text_color = visuals.text_color();
        let match_color = visuals.warn_fg_color.gamma_multiply(0.3);
        // The other copies of a selection within a line (and not just spaces) show faintly.
        let copies_of = (sels.len() == 1)
            .then(|| doc.selected_text())
            .filter(|s| !s.contains('\n') && !s.trim().is_empty());
        let copy_color = visuals.selection.bg_fill.gamma_multiply(0.4);
        let mut cursor_rect = None;
        let mut other_carets = Vec::new();
        let full_rows = |y: f32, rows: usize| {
            Rect::from_min_size(pos2(clip.min.x, y), vec2(clip.width(), rows as f32 * row_h))
        };
        if let Some(diff) = &view.diff {
            // The empty rows before the lines on screen, and after the text.
            let from = diff.pad.partition_point(|p| p.0 < first);
            for &(line, rows) in diff.pad[from..].iter().take_while(|p| p.0 <= end) {
                let below = match line < n_lines {
                    true => view.line_row(line),
                    false => total_rows,
                };
                let y = rect.min.y + below.saturating_sub(rows) as f32 * row_h;
                painter.rect_filled(full_rows(y, rows), 0.0, diff.filler);
            }
        }
        for line in first..end {
            if view.is_hidden(line) {
                continue;
            }
            let top = pos2(text_origin.x, line_y(view, line));
            if let Some(diff) = &view.diff {
                let i = diff.lines.partition_point(|(r, _)| r.end <= line);
                if let Some((r, color)) = diff.lines.get(i)
                    && r.start <= line
                {
                    painter.rect_filled(full_rows(top.y, 1), 0.0, *color);
                }
            }
            let start = doc.rope.line_to_char(line);
            let text = line_text(&doc.rope, line);
            let laid = match view.highlight.spans(line) {
                Some(spans) => metrics.layout_spans(ui, text, spans, text_color),
                None => metrics.layout(ui, text, text_color),
            };
            view.max_cols = view
                .max_cols
                .max((laid.galley.size().x / char_w).ceil() as usize);
            let pos_at = |c: usize| top + laid.pos(text, c - start, style.tab_width);
            let line_end = start + text.len_chars();
            // Rects covering a highlight, one per screen row. One covering the line break
            // gets a little tail past the text.
            let span = |r: &Range<usize>| {
                if r.start > line_end || r.end <= start {
                    return Vec::new();
                }
                let (a, b) = (r.start.max(start), r.end.min(line_end));
                let tail = if r.end > line_end { char_w * 0.6 } else { 0.0 };
                if a == b && tail == 0.0 {
                    return Vec::new();
                }
                let (pa, pb) = (pos_at(a), pos_at(b));
                let rows = ((pb.y - pa.y) / row_h).round() as usize;
                (0..=rows)
                    .map(|i| {
                        let y = pa.y + i as f32 * row_h;
                        let x0 = if i == 0 { pa.x } else { top.x };
                        let x1 = if i == rows {
                            pb.x + tail
                        } else {
                            let row = ((y - top.y) / row_h).round() as usize;
                            top.x + laid.galley.rows[row].rect().max.x
                        };
                        Rect::from_min_max(pos2(x0, y), pos2(x1, y + row_h))
                    })
                    .collect()
            };

            // The selections that touch this line (they're in text order).
            let from = sels.partition_point(|s| s.range().end < start);
            let here = (sels[from..].iter().enumerate())
                .map(|(i, s)| (from + i, s))
                .take_while(|(_, s)| s.range().start <= line_end);
            let caret_here = |s: &Selection| (start..=line_end).contains(&s.head);
            if here.clone().any(|(_, s)| s.is_empty() && caret_here(s)) {
                let full = Rect::from_min_size(
                    pos2(clip.min.x, top.y),
                    vec2(clip.width(), laid.galley.size().y.max(row_h)),
                );
                painter.rect_filled(full, 0.0, visuals.faint_bg_color);
            }
            if let Some(needle) = &copies_of {
                let sel = doc.sel.range();
                for c in occurrences(&text.to_string(), needle) {
                    let c = start + c.start..start + c.end;
                    if c != sel {
                        for r in span(&c) {
                            painter.rect_filled(r, 2.0, copy_color);
                        }
                    }
                }
            }
            let from = matches.partition_point(|m| m.end <= start);
            for m in matches[from..].iter().take_while(|m| m.start <= line_end) {
                for r in span(m) {
                    painter.rect_filled(r, 2.0, match_color);
                }
            }
            for (_, s) in here.clone() {
                for r in span(&s.range()) {
                    painter.rect_filled(r, 0.0, visuals.selection.bg_fill);
                }
            }
            painter.galley(top, laid.galley.clone(), text_color);
            if style.whitespace {
                let weak = visuals.weak_text_color();
                let (ink, stroke) = (weak.gamma_multiply(0.6), (1.0, weak.gamma_multiply(0.6)));
                let mut d = 0;
                for c in text.chars() {
                    let n = match c {
                        '\t' => style.tab_width - d % style.tab_width,
                        _ => 1,
                    };
                    if c == ' ' || c == '\t' {
                        let p = top + laid.pos_display(d);
                        if !style.wrap && p.x > clip.max.x {
                            break;
                        }
                        let mid = p.y + row_h / 2.0;
                        if c == ' ' {
                            painter.circle_filled(pos2(p.x + char_w / 2.0, mid), 1.2, ink);
                        } else {
                            // To the tab stop, or the row's end when the tab is wrapped.
                            let row = ((p.y - top.y) / row_h).round() as usize;
                            let row_end = top.x + laid.galley.rows[row].rect().max.x;
                            let x1 = (p.x + n as f32 * char_w).min(row_end) - char_w * 0.2;
                            let tip = pos2(x1, mid);
                            let h = (row_h * 0.15).min(x1 - p.x);
                            painter.line_segment([pos2(p.x + char_w * 0.2, mid), tip], stroke);
                            painter.line_segment([tip, pos2(x1 - h, mid - h)], stroke);
                            painter.line_segment([tip, pos2(x1 - h, mid + h)], stroke);
                        }
                    }
                    d += n;
                }
                // What saving writes after the line; the last line has none.
                if line + 1 < doc.rope.len_lines() && !view.folds.contains(&line) {
                    let last = laid.galley.rows.last().map_or(Rect::ZERO, |r| r.rect());
                    let tag_font = FontId::monospace(font.size * 0.7);
                    let tag = painter.layout_no_wrap(doc.eol.label().into(), tag_font, weak);
                    let y = top.y + last.min.y + (row_h - tag.size().y) / 2.0;
                    let at = pos2(top.x + last.max.x + char_w * 0.5, y);
                    let r = Rect::from_min_size(at, tag.size()).expand2(vec2(2.0, 0.0));
                    painter.rect_filled(r, 2.0, visuals.widgets.inactive.weak_bg_fill);
                    painter.galley(at, tag, weak);
                }
            }
            if view.folds.contains(&line) {
                // "…" after the text: there's more.
                let last = laid.galley.rows.last().map_or(Rect::ZERO, |r| r.rect());
                let at = pos2(top.x + last.max.x + char_w, top.y + last.min.y);
                let r = Rect::from_min_size(at, vec2(3.0 * char_w, row_h)).shrink2(vec2(0.0, 2.0));
                painter.rect_filled(r, 3.0, visuals.widgets.inactive.weak_bg_fill);
                let weak = visuals.weak_text_color();
                painter.text(r.center(), Align2::CENTER_CENTER, "…", font.clone(), weak);
            }
            for (i, s) in here.filter(|(_, s)| caret_here(s)) {
                let caret = Rect::from_min_size(pos_at(s.head), vec2(2.0, row_h));
                match i == main {
                    true => cursor_rect = Some(caret),
                    false => other_carets.push(caret),
                }
            }
        }

        // The cursor's line may be off screen when it has to be scrolled into view.
        let cursor_rect = cursor_rect.unwrap_or_else(|| {
            let start = doc.rope.line_to_char(head_line);
            let text = line_text(&doc.rope, head_line);
            let laid = metrics.layout(ui, text, text_color);
            let top = pos2(text_origin.x, line_y(view, head_line));
            let p = top + laid.pos(text, doc.sel.head - start, style.tab_width);
            Rect::from_min_size(p, vec2(2.0, row_h))
        });
        if view.reveal_cursor {
            view.reveal_cursor = false;
            // Keep the cursor clear of the gutter, which covers the left of the text.
            let margin = cursor_rect.expand2(vec2(4.0 * char_w, 0.0));
            ui.scroll_to_rect(margin.with_min_x(margin.min.x - gutter_w - PAD), None);
        }
        if focused {
            for caret in other_carets {
                painter.rect_filled(caret, 0.0, visuals.text_cursor.stroke.color);
            }
            if view.preedit.is_empty() {
                painter.rect_filled(cursor_rect, 0.0, visuals.text_cursor.stroke.color);
            } else {
                let galley = metrics.layout_str(ui, &view.preedit, text_color);
                let r = Rect::from_min_size(cursor_rect.min, galley.size());
                painter.rect_filled(r, 0.0, visuals.extreme_bg_color);
                painter.galley(r.min, galley, text_color);
                painter.hline(r.x_range(), r.max.y - 1.0, (1.0, text_color));
            }
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect: clip,
                    cursor_rect,
                    should_interrupt_composition: false,
                });
            });
        }

        // Line numbers stay put when scrolling sideways, over the text that scrolls under them.
        let gutter = Rect::from_min_size(clip.min, vec2(gutter_w, clip.height()));
        painter.rect_filled(gutter, 0.0, visuals.panel_fill);
        let weak = visuals.weak_text_color();
        let marker_font = FontId::proportional(font.size * 0.85);
        // The change bars, at the left of the fold markers' column.
        let bar_x = gutter.max.x - marker_w;
        let changes = &view.changes;
        let from = changes.deleted.partition_point(|&d| d < first);
        for &line in changes.deleted[from..].iter().take_while(|&&d| d <= end) {
            // A small red triangle on the border where the lines were.
            let y = rect.min.y + view.line_row(line.min(n_lines)) as f32 * row_h;
            let h = row_h * 0.25;
            let points = vec![
                pos2(bar_x, y - h),
                pos2(bar_x + h * 1.2, y),
                pos2(bar_x, y + h),
            ];
            painter.add(egui::Shape::convex_polygon(
                points,
                DELETED,
                egui::Stroke::NONE,
            ));
        }
        for line in (first..end).filter(|&l| !view.is_hidden(l)) {
            let color = if line == head_line { text_color } else { weak };
            let y = line_y(view, line);
            let i = changes.lines.partition_point(|(r, _)| r.end <= line);
            if let Some((r, bar)) = changes.lines.get(i)
                && r.start <= line
            {
                let rows = view.line_row(line + 1) - view.line_row(line);
                let size = vec2(3.0, rows as f32 * row_h);
                painter.rect_filled(Rect::from_min_size(pos2(bar_x, y), size), 0.0, *bar);
            }
            let pos = pos2(gutter.max.x - marker_w - char_w * 0.5, y);
            painter.text(pos, Align2::RIGHT_TOP, line + 1, font.clone(), color);
            let marker = if view.folds.contains(&line) {
                Some(icon::CARET_RIGHT)
            } else if view.diff.is_none() && foldable(&doc.rope, line, style.tab_width) {
                Some(icon::CARET_DOWN)
            } else {
                None
            };
            if let Some(marker) = marker {
                let at = pos2(gutter.max.x - marker_w * 0.5, y + row_h * 0.5);
                painter.text(at, Align2::CENTER_CENTER, marker, marker_font.clone(), weak);
            }
        }
    });
    view.offset = out.state.clamped_offset();
}

struct Metrics {
    font: FontId,
    tab_width: usize,
    row_h: f32,
    /// Columns per row when wrapping.
    wrap: Option<usize>,
}

/// A line as drawn: its rows are separated by line breaks in the galley, before the display
/// columns in `breaks`.
struct Laid {
    galley: Arc<Galley>,
    breaks: Vec<usize>,
}

impl Laid {
    /// Where char `col` of `line` is drawn, from the line's top left.
    fn pos(&self, line: RopeSlice, col: usize, tab_width: usize) -> egui::Vec2 {
        self.pos_display(display_col(line, col, tab_width))
    }

    /// Where display column `d` (tabs expanded) is drawn, from the line's top left.
    fn pos_display(&self, d: usize) -> egui::Vec2 {
        let g = d + self.breaks.partition_point(|&b| b <= d);
        self.galley.pos_from_cursor(CCursor::new(g)).min.to_vec2()
    }

    /// The char of `line` nearest to `pos` (from the line's top left).
    fn col_at(&self, line: RopeSlice, pos: egui::Vec2, tab_width: usize) -> usize {
        let g = self.galley.cursor_from_pos(pos).index.0;
        // Break `j` is the galley's char `b + j`.
        let before = (0..)
            .zip(&self.breaks)
            .take_while(|(j, b)| *b + j < g)
            .count();
        char_col(line, g - before, tab_width)
    }
}

impl Metrics {
    /// Where `line` wraps (display columns).
    fn breaks(&self, line: RopeSlice) -> Vec<usize> {
        let mut breaks = Vec::new();
        if let Some(cols) = self.wrap {
            wrap(displayed(line, self.tab_width), cols, |b| breaks.push(b));
        }
        breaks
    }

    fn layout(&self, ui: &Ui, line: RopeSlice, color: Color32) -> Laid {
        let breaks = self.breaks(line);
        let mut text = String::with_capacity(line.len_bytes() + breaks.len());
        push_rows(&mut text, displayed(line, self.tab_width), 0, &breaks);
        let galley = ui.painter().layout_no_wrap(text, self.font.clone(), color);
        Laid { galley, breaks }
    }

    /// A line in the colours of its syntax `spans`; text between spans gets `color`.
    fn layout_spans(&self, ui: &Ui, line: RopeSlice, spans: &[Span], color: Color32) -> Laid {
        let text = line.to_string();
        let breaks = self.breaks(line);
        let mut job = egui::text::LayoutJob::default();
        let (mut col, mut expanded, mut piece, mut at) = (0, String::new(), String::new(), 0);
        let mut add =
            |job: &mut egui::text::LayoutJob, range: Range<usize>, span: Option<&Span>| {
                let from = col;
                expanded.clear();
                push_expanded(&mut expanded, text[range].chars(), &mut col, self.tab_width);
                piece.clear();
                push_rows(&mut piece, expanded.chars(), from, &breaks);
                let color = span.map_or(color, |s| s.color);
                let format = egui::TextFormat {
                    font_id: self.font.clone(),
                    color,
                    italics: span.is_some_and(|s| s.italic),
                    underline: match span {
                        Some(s) if s.underline => egui::Stroke::new(1.0, color),
                        _ => egui::Stroke::NONE,
                    },
                    ..Default::default()
                };
                job.append(&piece, 0.0, format);
            };
        for span in spans {
            if span.range.start > at {
                add(&mut job, at..span.range.start, None);
            }
            add(&mut job, span.range.clone(), Some(span));
            at = span.range.end;
        }
        if at < text.len() {
            add(&mut job, at..text.len(), None);
        }
        let galley = ui.painter().layout_job(job);
        Laid { galley, breaks }
    }

    fn layout_str(&self, ui: &Ui, text: &str, color: Color32) -> Arc<Galley> {
        ui.painter()
            .layout_no_wrap(text.to_owned(), self.font.clone(), color)
    }

    /// The char under `pos`, given where the text starts on screen.
    fn hit(&self, ui: &Ui, rope: &Rope, view: &View, origin: Pos2, pos: Pos2) -> usize {
        let row = ((pos.y - origin.y) / self.row_h).floor().max(0.0) as usize;
        let (line, row) = view.row_line(row, rope.len_lines());
        rope.line_to_char(line) + self.col_at(ui, rope, line, row, pos.x - origin.x)
    }

    /// The char at `x` on screen row `row` of `line`.
    fn col_at(&self, ui: &Ui, rope: &Rope, line: usize, row: usize, x: f32) -> usize {
        let text = line_text(rope, line);
        let laid = self.layout(ui, text, Color32::WHITE);
        let y = (row as f32 + 0.5) * self.row_h;
        laid.col_at(text, vec2(x, y), self.tab_width)
    }

    /// Where char `at` is drawn: x, and the screen row within its line.
    fn pos_of(&self, ui: &Ui, rope: &Rope, at: usize) -> (f32, usize) {
        let line = rope.char_to_line(at);
        let text = line_text(rope, line);
        let laid = self.layout(ui, text, Color32::WHITE);
        let p = laid.pos(text, at - rope.line_to_char(line), self.tab_width);
        (p.x, (p.y / self.row_h).round() as usize)
    }
}

/// Where `needle` occurs in `line`, as char ranges, not overlapping.
fn occurrences(line: &str, needle: &str) -> Vec<Range<usize>> {
    let (mut byte, mut char) = (0, 0);
    let n = needle.chars().count();
    line.match_indices(needle)
        .map(|(at, _)| {
            char += line[byte..at].chars().count();
            byte = at;
            char..char + n
        })
        .collect()
}

/// A line without its line break.
fn line_text(rope: &Rope, line: usize) -> RopeSlice<'_> {
    trim_eol(rope.line(line))
}

pub(crate) fn trim_eol(text: RopeSlice) -> RopeSlice {
    let len = text.len_chars();
    if len > 0 && text.char(len - 1) == '\n' {
        text.slice(..len - 1)
    } else {
        text
    }
}

/// The chars of `line` as drawn: tabs become spaces up to the next stop.
// shortcut: whole lines are laid out, so a single huge line (minified files) is slow to draw;
// lay out only the visible columns if that matters.
fn displayed(line: RopeSlice<'_>, tab_width: usize) -> impl Iterator<Item = char> + '_ {
    let mut col = 0;
    line.chars().flat_map(move |c| {
        let (c, n) = match c {
            '\t' => (' ', tab_width - col % tab_width),
            c => (c, 1),
        };
        col += n;
        std::iter::repeat_n(c, n)
    })
}

#[cfg(test)]
fn expand_tabs(line: RopeSlice, tab_width: usize) -> String {
    displayed(line, tab_width).collect()
}

/// Wraps displayed chars at `cols` columns: calls `row` with the column each new row starts
/// at. A row ends after its last space, or mid-word when a word is longer than a row.
// shortcut: counts every char as one column, so wide chars (CJK, emoji) overflow the row;
// measure glyph widths if that matters.
fn wrap(chars: impl Iterator<Item = char>, cols: usize, mut row: impl FnMut(usize)) {
    let (mut start, mut after_space) = (0, 0);
    for (i, c) in chars.enumerate() {
        if i - start == cols {
            start = if after_space > start { after_space } else { i };
            row(start);
        }
        if c == ' ' {
            after_space = i + 1;
        }
    }
}

/// The width of `line` (from the rope, with its line break) in columns, with every tab at
/// its widest: its displayed width, or a little more with tabs. Most lines are narrower than
/// the window even so, and take one row without being wrapped.
fn width(line: RopeSlice, tab_width: usize) -> usize {
    let line = trim_eol(line);
    let tabs: usize = line
        .chunks()
        .map(|c| c.bytes().filter(|&b| b == b'\t').count())
        .sum();
    line.len_chars() + tabs * (tab_width - 1)
}

/// How many screen rows `line` (from the rope, with its line break) takes at `cols` columns.
fn rows_of(line: RopeSlice, cols: usize, tab_width: usize) -> usize {
    let mut rows = 1;
    wrap(displayed(trim_eol(line), tab_width), cols, |_| rows += 1);
    rows
}

/// Appends displayed chars that start at column `from`, with a line break before each of the
/// `breaks` columns.
fn push_rows(out: &mut String, chars: impl Iterator<Item = char>, from: usize, breaks: &[usize]) {
    let mut next = breaks.partition_point(|&b| b < from);
    for (i, c) in chars.enumerate() {
        if breaks.get(next) == Some(&(from + i)) {
            out.push('\n');
            next += 1;
        }
        out.push(c);
    }
}

/// Appends `chars` with tabs expanded to spaces; `col` is the column `out` ends at.
fn push_expanded(
    out: &mut String,
    chars: impl Iterator<Item = char>,
    col: &mut usize,
    tab_width: usize,
) {
    for c in chars {
        if c == '\t' {
            let n = tab_width - *col % tab_width;
            out.extend(std::iter::repeat_n(' ', n));
            *col += n;
        } else {
            out.push(c);
            *col += 1;
        }
    }
}

/// Position in the tab-expanded line of char `col`.
fn display_col(line: RopeSlice, col: usize, tab_width: usize) -> usize {
    line.chars().take(col).fold(0, |d, c| {
        if c == '\t' {
            d + tab_width - d % tab_width
        } else {
            d + 1
        }
    })
}

/// The char at position `display` of the tab-expanded line; inside a tab, the nearer edge.
fn char_col(line: RopeSlice, display: usize, tab_width: usize) -> usize {
    let mut d = 0;
    for (i, c) in line.chars().enumerate() {
        let w = if c == '\t' {
            tab_width - d % tab_width
        } else {
            1
        };
        if display < d + w {
            return if display - d <= w / 2 { i } else { i + 1 };
        }
        d += w;
    }
    line.len_chars()
}

#[expect(clippy::too_many_arguments)]
fn on_pointer(
    ui: &Ui,
    doc: &mut Doc,
    view: &mut View,
    metrics: &Metrics,
    response: &egui::Response,
    origin: Pos2,
    clip: Rect,
    markers: Range<f32>,
) {
    // The fold marker's line under `pos`, if there's one there.
    let marker_at = |doc: &Doc, view: &View, pos: Pos2| {
        if !markers.contains(&pos.x) {
            return None;
        }
        let row = ((pos.y - origin.y) / metrics.row_h).floor().max(0.0) as usize;
        let (line, row_in_line) = view.row_line(row, doc.rope.len_lines());
        let marked = view.folds.contains(&line) || foldable(&doc.rope, line, metrics.tab_width);
        (row_in_line == 0 && marked).then_some(line)
    };
    if response.hovered()
        && let Some(hover) = ui.input(|i| i.pointer.hover_pos())
    {
        let icon = if marker_at(doc, view, hover).is_some() {
            CursorIcon::PointingHand
        } else if hover.x < markers.end - PAD {
            // The line numbers.
            CursorIcon::Default
        } else {
            CursorIcon::Text
        };
        ui.ctx().set_cursor_icon(icon);
    }
    let (pressed, pos, time, mods) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.interact_pos(),
            i.time,
            i.modifiers,
        )
    });
    let (shift, ctrl) = (mods.shift, mods.command);
    let Some(pos) = pos else { return };
    // A press on a fold marker folds or opens that block.
    if pressed
        && response.contains_pointer()
        && let Some(line) = marker_at(doc, view, pos)
    {
        toggle_fold(doc, view, line, metrics.tab_width);
        // Not the start of a drag selection.
        view.clicks.0 = 0;
        response.request_focus();
        ui.ctx().request_repaint();
        return;
    }
    if pressed && response.contains_pointer() {
        response.request_focus();
        ui.memory_mut(|m| m.interrupt_ime());
        view.preedit.clear();
        let at = metrics.hit(ui, &doc.rope, view, origin, pos);
        let (count, last_time, last_at) = view.clicks;
        let count = if time - last_time < 0.4 && last_at == at {
            count % 3 + 1
        } else {
            1
        };
        view.clicks = (count, time, at);
        match count {
            1 if ctrl && shift => {
                column_carets(doc, at, metrics.tab_width);
                // Dragging doesn't stretch a column of carets.
                view.clicks.0 = 0;
            }
            // Dragging afterwards selects with the new caret.
            1 if ctrl => toggle_caret(doc, at),
            1 if shift => doc.select(Selection {
                anchor: doc.sel.anchor,
                head: at,
            }),
            1 => doc.select(Selection::cursor(at)),
            2 => {
                let r = word_at(&doc.rope, at);
                doc.select(Selection {
                    anchor: r.start,
                    head: r.end,
                });
            }
            _ => {
                let line = doc.rope.char_to_line(at);
                let end = if line + 1 < doc.rope.len_lines() {
                    doc.rope.line_to_char(line + 1)
                } else {
                    doc.len_chars()
                };
                doc.select(Selection {
                    anchor: doc.rope.line_to_char(line),
                    head: end,
                });
            }
        }
        doc.break_undo_group();
        view.preferred_x = None;
    } else if response.dragged() && view.clicks.0 == 1 {
        let head = metrics.hit(ui, &doc.rope, view, origin, pos);
        let main = Selection { head, ..doc.sel };
        // Carets the selection grows over merge into it.
        let others = std::mem::take(&mut doc.others);
        doc.set_carets(main, others);
        if !clip.contains(pos) {
            view.reveal_cursor = true;
            ui.ctx().request_repaint();
        }
    }

    // Middle click pastes the PRIMARY selection where it was clicked.
    let pasted = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            Event::MiddleClickPaste { pos, text } if response.rect.contains(*pos) => {
                Some((*pos, text.clone()))
            }
            _ => None,
        })
    });
    if let Some((pos, text)) = pasted
        && doc.read_only.is_none()
    {
        let at = metrics.hit(ui, &doc.rope, view, origin, pos);
        doc.replace(at..at, &text.replace("\r\n", "\n"), EditKind::Other);
        response.request_focus();
    }
}

fn on_event(
    ui: &Ui,
    doc: &mut Doc,
    view: &mut View,
    style: &Style,
    metrics: &Metrics,
    event: &Event,
) {
    let editable = doc.read_only.is_none();
    match event {
        Event::Text(text) if editable && text != "\n" && text != "\r" => {
            insert(doc, view, text, EditKind::Typing);
        }
        Event::Paste(text) if editable => paste(doc, view, &text.replace("\r\n", "\n")),
        Event::Copy => copy(ui.ctx(), doc),
        Event::Cut => cut(ui.ctx(), doc),
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => on_key(ui, doc, view, style, metrics, *key, *modifiers),
        Event::Ime(ime) if editable => match ime {
            // Wayland answers every move of the IME cursor area (e.g. each scroll) with an
            // empty composition: that must not scroll back to the cursor.
            ImeEvent::Preedit { text, .. } if text.is_empty() => view.preedit.clear(),
            ImeEvent::Preedit { text, .. } => {
                delete_selections(doc);
                view.preedit.clone_from(text);
                view.reveal();
            }
            ImeEvent::Commit(text) => {
                view.preedit.clear();
                if !text.is_empty() && text != "\n" && text != "\r" {
                    insert(doc, view, text, EditKind::Typing);
                }
            }
            ImeEvent::DeleteSurrounding {
                before_chars,
                after_chars,
            } => {
                let head = doc.sel.head;
                let range =
                    head.saturating_sub(*before_chars)..(head + after_chars).min(doc.len_chars());
                doc.replace(range, "", EditKind::Other);
            }
            #[expect(deprecated)]
            ImeEvent::Enabled | ImeEvent::Disabled => {}
        },
        _ => {}
    }
}

/// Every selection in text order, and which one is the main one.
fn all(doc: &Doc) -> (Vec<Selection>, usize) {
    let at = doc
        .others
        .partition_point(|s| s.range().start < doc.sel.range().start);
    let mut sels = doc.others.clone();
    sels.insert(at, doc.sel);
    (sels, at)
}

/// One edit per selection (`f` gets its index in text order), as one undo step; each caret
/// ends up after its new text. `None` leaves that caret where it is. Deletions that overlap
/// (Backspace at carets close together) become one.
fn edit_each(
    doc: &mut Doc,
    kind: EditKind,
    mut f: impl FnMut(&Rope, usize, Selection) -> Option<(Range<usize>, String)>,
) {
    let (sels, main) = all(doc);
    let planned: Vec<_> = (sels.iter().enumerate())
        .map(|(i, &s)| f(&doc.rope, i, s))
        .collect();
    let mut sorted: Vec<_> = planned.iter().flatten().cloned().collect();
    sorted.sort_by_key(|(r, _)| r.start);
    let mut edits: Vec<(Range<usize>, String)> = Vec::with_capacity(sorted.len());
    for (range, text) in sorted {
        match edits.last_mut() {
            Some((last, _)) if range.start < last.end => last.end = last.end.max(range.end),
            _ => edits.push((range, text)),
        }
    }
    let mut after: Vec<Selection> = (sels.iter().zip(&planned))
        .map(|(s, planned)| match planned {
            Some((range, text)) => {
                Selection::cursor(map_pos(range.start, &edits) + text.chars().count())
            }
            None => Selection {
                anchor: map_pos(s.anchor, &edits),
                head: map_pos(s.head, &edits),
            },
        })
        .collect();
    let main = after.remove(main);
    doc.edit_carets(edits, kind, main, after);
}

/// Moves every caret to its target (one per selection, in text order), or extends each
/// selection there.
fn move_each(doc: &mut Doc, view: &mut View, extend: bool, targets: Vec<usize>) {
    let (sels, main) = all(doc);
    let mut moved: Vec<Selection> = (sels.into_iter().zip(targets))
        .map(|(s, at)| match at {
            at if extend => Selection {
                anchor: s.anchor,
                head: at,
            },
            at => Selection::cursor(at),
        })
        .collect();
    let main = moved.remove(main);
    doc.set_carets(main, moved);
    doc.break_undo_group();
    view.reveal();
}

fn insert(doc: &mut Doc, view: &mut View, text: &str, kind: EditKind) {
    edit_each(doc, kind, |_, _, s| Some((s.range(), text.to_owned())));
    view.reveal();
}

/// Pastes `text`, a line at each caret when it has as many lines as there are carets.
fn paste(doc: &mut Doc, view: &mut View, text: &str) {
    let lines: Vec<&str> = text.split('\n').collect();
    let carets = doc.others.len() + 1;
    edit_each(doc, EditKind::Other, |_, i, s| {
        let piece = if carets > 1 && lines.len() == carets {
            lines[i]
        } else {
            text
        };
        Some((s.range(), piece.to_owned()))
    });
    view.reveal();
}

/// Copies the selected text, one line per selection when there are several.
pub fn copy(ctx: &egui::Context, doc: &Doc) {
    let (sels, _) = all(doc);
    let texts: Vec<String> = (sels.iter())
        .filter(|s| !s.is_empty())
        .map(|s| doc.slice(s.range()))
        .collect();
    if !texts.is_empty() {
        ctx.copy_text(texts.join("\n"));
    }
}

pub fn cut(ctx: &egui::Context, doc: &mut Doc) {
    if doc.read_only.is_none() {
        copy(ctx, doc);
        delete_selections(doc);
    }
}

fn delete_selections(doc: &mut Doc) {
    edit_each(doc, EditKind::Other, |_, _, s| {
        (!s.is_empty()).then(|| (s.range(), String::new()))
    });
}

pub fn select_all(doc: &mut Doc) {
    doc.select(Selection {
        anchor: 0,
        head: doc.len_chars(),
    });
}

/// Moves the cursor to the start of `line` (0-based).
pub fn go_to_line(doc: &mut Doc, view: &mut View, line: usize) {
    let line = line.min(doc.rope.len_lines() - 1);
    doc.select(Selection::cursor(doc.rope.line_to_char(line)));
    doc.break_undo_group();
    view.reveal();
}

/// Ctrl+click: a caret at `at` besides the others, or without the one that's there.
fn toggle_caret(doc: &mut Doc, at: usize) {
    let (mut sels, main) = all(doc);
    let here = sels.iter().position(|s| s.is_empty() && s.head == at);
    match here {
        Some(i) if sels.len() > 1 => {
            sels.remove(i);
            // The main caret gone: the next one (or the last) takes over.
            let main = if i < main || (i == main && i == sels.len()) {
                main - 1
            } else {
                main
            };
            let main_sel = sels.remove(main);
            doc.set_carets(main_sel, sels);
        }
        _ => {
            let mut others = std::mem::take(&mut doc.others);
            others.push(doc.sel);
            doc.set_carets(Selection::cursor(at), others);
        }
    }
}

/// Ctrl+Shift+click: a caret on every line from the main caret's to `at`'s, in `at`'s column
/// (as displayed, so tabs line up); on a shorter line at its end.
fn column_carets(doc: &mut Doc, at: usize, tab_width: usize) {
    let rope = &doc.rope;
    let line = rope.char_to_line(at);
    let col = display_col(
        line_text(rope, line),
        at - rope.line_to_char(line),
        tab_width,
    );
    let from = rope.char_to_line(doc.sel.head);
    let others = (from.min(line)..=from.max(line))
        .filter(|&l| l != line)
        .map(|l| {
            let text = line_text(rope, l);
            Selection::cursor(rope.line_to_char(l) + char_col(text, col, tab_width))
        })
        .collect();
    doc.set_carets(Selection::cursor(at), others);
}

/// 1-based line and column of the cursor.
pub fn line_col(doc: &Doc) -> (usize, usize) {
    let line = doc.rope.char_to_line(doc.sel.head);
    (line + 1, doc.sel.head - doc.rope.line_to_char(line) + 1)
}

fn on_key(
    ui: &Ui,
    doc: &mut Doc,
    view: &mut View,
    style: &Style,
    metrics: &Metrics,
    key: Key,
    mods: egui::Modifiers,
) {
    let (shift, word) = (mods.shift, mods.command);
    let editable = doc.read_only.is_none();
    let rope = &doc.rope;
    // Where a key moves the caret of selection `sel`.
    let target = |sel: Selection| {
        let head = sel.head;
        match key {
            Key::ArrowLeft if !shift && !sel.is_empty() => sel.range().start,
            Key::ArrowRight if !shift && !sel.is_empty() => sel.range().end,
            Key::ArrowLeft if word => word_left(rope, head),
            Key::ArrowRight if word => word_right(rope, head),
            Key::ArrowLeft => head.saturating_sub(1),
            Key::ArrowRight => (head + 1).min(rope.len_chars()),
            Key::Home if word => 0,
            Key::End if word => rope.len_chars(),
            Key::Home => {
                let line = rope.char_to_line(head);
                let start = rope.line_to_char(line);
                let indent = start + leading_whitespace(line_text(rope, line));
                if head == indent { start } else { indent }
            }
            _ => {
                let line = rope.char_to_line(head);
                rope.line_to_char(line) + line_text(rope, line).len_chars()
            }
        }
    };
    if matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End) {
        let targets = all(doc).0.into_iter().map(target).collect();
        move_each(doc, view, shift, targets);
        return;
    }
    let lines = match key {
        Key::ArrowUp if !word => -1,
        Key::ArrowDown if !word => 1,
        Key::PageUp => -(view.page_lines as isize),
        Key::PageDown => view.page_lines as isize,
        _ => 0,
    };
    if lines != 0 {
        vertical(ui, doc, view, metrics, lines, shift);
        return;
    }

    match key {
        Key::A if word => select_all(doc),
        Key::Z if word && shift => {
            doc.redo();
            view.reveal();
        }
        Key::Z if word => {
            doc.undo();
            view.reveal();
        }
        Key::Y if word => {
            doc.redo();
            view.reveal();
        }
        // Back to one caret, then to no selection.
        Key::Escape if !doc.others.is_empty() => doc.others.clear(),
        Key::Escape => doc.sel = Selection::cursor(doc.sel.head),
        _ if !editable => {}
        Key::Backspace | Key::Delete => {
            let backspace = key == Key::Backspace;
            let kind = if all(doc).0.iter().any(|s| !s.is_empty()) {
                EditKind::Other
            } else {
                EditKind::Deleting
            };
            edit_each(doc, kind, |rope, _, s| {
                let head = s.head;
                let range = match () {
                    _ if !s.is_empty() => s.range(),
                    _ if backspace && head == 0 => return None,
                    _ if backspace && word => word_left(rope, head)..head,
                    _ if backspace => head - backspace_width(rope, head, style)..head,
                    _ if head == rope.len_chars() => return None,
                    _ if word => head..word_right(rope, head),
                    _ => head..head + 1,
                };
                Some((range, String::new()))
            });
            view.reveal();
        }
        Key::Enter => {
            doc.break_undo_group();
            // Carry the indentation over, but not past the cursor.
            edit_each(doc, EditKind::Other, |rope, _, s| {
                let at = s.range().start;
                let line = rope.char_to_line(at);
                let start = rope.line_to_char(line);
                let indent_len = leading_whitespace(line_text(rope, line)).min(at - start);
                let indent = rope.slice(start..start + indent_len);
                Some((s.range(), format!("\n{indent}")))
            });
            view.reveal();
        }
        Key::Tab => indent(doc, style, shift),
        _ => {}
    }
}

fn vertical(
    ui: &Ui,
    doc: &mut Doc,
    view: &mut View,
    metrics: &Metrics,
    lines: isize,
    extend: bool,
) {
    // Screen rows: through the rows of a wrapped line too. The main caret aims for the x it
    // started from (`preferred_x`), the others for their own.
    let rope = &doc.rope;
    let n_lines = rope.len_lines();
    let (sels, main) = all(doc);
    let mut preferred = view.preferred_x;
    let moved: Vec<usize> = (sels.iter().enumerate())
        .map(|(i, s)| {
            let (x, row_in_line) = metrics.pos_of(ui, rope, s.head);
            let row = view.line_row(rope.char_to_line(s.head)) + row_in_line;
            let target = row
                .saturating_add_signed(lines)
                .min(view.total_rows(n_lines) - 1);
            if target == row && lines < 0 {
                0
            } else if target == row {
                rope.len_chars()
            } else {
                let x = if i == main {
                    *preferred.get_or_insert(x)
                } else {
                    x
                };
                let (line, row) = view.row_line(target, n_lines);
                rope.line_to_char(line) + metrics.col_at(ui, rope, line, row, x)
            }
        })
        .collect();
    move_each(doc, view, extend, moved);
    view.preferred_x = preferred;
}

/// Backspace in leading spaces goes back to the previous tab stop when indenting with spaces.
fn backspace_width(rope: &Rope, head: usize, style: &Style) -> usize {
    let line = rope.char_to_line(head);
    let col = head - rope.line_to_char(line);
    let only_spaces = rope.slice(head - col..head).chars().all(|c| c == ' ');
    if style.insert_spaces && col > 0 && only_spaces {
        (col - 1) % style.tab_width + 1
    } else {
        1
    }
}

/// Tab / Shift+Tab. Selections within a line get spaces (or a tab) up to the next stop; once
/// one spans lines, or with Shift, the lines of all selections are indented or outdented.
fn indent(doc: &mut Doc, style: &Style, outdent: bool) {
    let rope = &doc.rope;
    let (sels, main) = all(doc);
    let lines = |s: &Selection| {
        let range = s.range();
        let first = rope.char_to_line(range.start);
        let last = rope.char_to_line(range.end);
        // A selection ending at the start of a line doesn't include that line.
        if last > first && range.end == rope.line_to_char(last) {
            first..=last - 1
        } else {
            first..=last
        }
    };
    let unit = if style.insert_spaces {
        " ".repeat(style.tab_width)
    } else {
        "\t".to_owned()
    };
    if !outdent && sels.iter().all(|s| lines(s).count() == 1) {
        edit_each(doc, EditKind::Other, |rope, _, s| {
            let at = s.range().start;
            let line = rope.char_to_line(at);
            let col = display_col(
                line_text(rope, line),
                at - rope.line_to_char(line),
                style.tab_width,
            );
            let text = if style.insert_spaces {
                " ".repeat(style.tab_width - col % style.tab_width)
            } else {
                unit.clone()
            };
            Some((s.range(), text))
        });
        return;
    }
    let mut all_lines: Vec<usize> = sels.iter().flat_map(lines).collect();
    all_lines.dedup();
    let edits: Vec<(Range<usize>, String)> = (all_lines.into_iter())
        .filter_map(|line| {
            let start = rope.line_to_char(line);
            let text = line_text(rope, line);
            if outdent {
                let n = match text.chars().next() {
                    Some('\t') => 1,
                    _ => text
                        .chars()
                        .take(style.tab_width)
                        .take_while(|&c| c == ' ')
                        .count(),
                };
                (n > 0).then(|| (start..start + n, String::new()))
            } else {
                (text.len_chars() > 0).then(|| (start..start, unit.clone()))
            }
        })
        .collect();
    let mut after: Vec<Selection> = (sels.iter())
        .map(|s| Selection {
            anchor: map_pos(s.anchor, &edits),
            head: map_pos(s.head, &edits),
        })
        .collect();
    let main = after.remove(main);
    doc.edit_carets(edits, EditKind::Other, main, after);
}

/// Where position `p` ends up after `edits` (sorted, non-overlapping); a position inside a
/// removed range moves to its start. Insertions exactly at `p` stay after it.
fn map_pos(p: usize, edits: &[(Range<usize>, String)]) -> usize {
    let mut shift: isize = 0;
    for (range, text) in edits {
        if range.start >= p {
            break;
        }
        if p < range.end {
            return range.start.saturating_add_signed(shift);
        }
        shift += text.chars().count() as isize - range.len() as isize;
    }
    p.saturating_add_signed(shift)
}

fn leading_whitespace(line: RopeSlice) -> usize {
    line.chars().take_while(|&c| c == ' ' || c == '\t').count()
}

/// Words, runs of punctuation and runs of spaces are the steps of Ctrl+arrows and double click.
fn class(c: char) -> u8 {
    if c == '\n' {
        0
    } else if c.is_whitespace() {
        1
    } else if c.is_alphanumeric() || c == '_' {
        2
    } else {
        3
    }
}

fn word_right(rope: &Rope, mut i: usize) -> usize {
    let n = rope.len_chars();
    if i < n && rope.char(i) == '\n' {
        return i + 1;
    }
    while i < n && class(rope.char(i)) == 1 {
        i += 1;
    }
    if i < n && rope.char(i) != '\n' {
        let k = class(rope.char(i));
        while i < n && class(rope.char(i)) == k {
            i += 1;
        }
    }
    i
}

fn word_left(rope: &Rope, mut i: usize) -> usize {
    if i > 0 && rope.char(i - 1) == '\n' {
        return i - 1;
    }
    while i > 0 && class(rope.char(i - 1)) == 1 {
        i -= 1;
    }
    if i > 0 && rope.char(i - 1) != '\n' {
        let k = class(rope.char(i - 1));
        while i > 0 && class(rope.char(i - 1)) == k {
            i -= 1;
        }
    }
    i
}

/// The word (or run of spaces or punctuation) around `at`, for double click.
fn word_at(rope: &Rope, at: usize) -> Range<usize> {
    let n = rope.len_chars();
    // A click lands between two chars: prefer a word on either side, then what's after it.
    let after = (at < n).then(|| class(rope.char(at))).filter(|&k| k != 0);
    let before = (at > 0)
        .then(|| class(rope.char(at - 1)))
        .filter(|&k| k != 0);
    let probe = match (before, after) {
        (Some(2), Some(k)) if k != 2 => at - 1,
        (_, Some(_)) => at,
        (Some(_), None) => at - 1,
        (None, None) => return at..at,
    };
    let k = class(rope.char(probe));
    let mut start = probe;
    while start > 0 && class(rope.char(start - 1)) == k {
        start -= 1;
    }
    let mut end = probe + 1;
    while end < n && class(rope.char(end)) == k {
        end += 1;
    }
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rope(s: &str) -> Rope {
        Rope::from_str(s)
    }

    #[test]
    fn tabs_map_between_chars_and_columns() {
        let r = rope("a\tb\t\tc");
        let line = r.line(0);
        assert_eq!(expand_tabs(line, 4), "a   b       c");
        assert_eq!(display_col(line, 2, 4), 4, "b sits at the first tab stop");
        assert_eq!(display_col(line, 5, 4), 12);
        assert_eq!(char_col(line, 4, 4), 2);
        assert_eq!(char_col(line, 2, 4), 1, "inside a tab: nearer edge (start)");
        assert_eq!(char_col(line, 3, 4), 2, "inside a tab: nearer edge (end)");
        assert_eq!(char_col(line, 99, 4), 6, "past the end");
    }

    #[test]
    fn word_steps() {
        let r = rope("foo_bar  (x)\nnext");
        assert_eq!(word_right(&r, 0), 7);
        assert_eq!(word_right(&r, 7), 10, "spaces then the punctuation run");
        assert_eq!(word_right(&r, 12), 13, "a line break is its own step");
        assert_eq!(word_left(&r, 13), 12);
        assert_eq!(word_left(&r, 9), 0, "spaces then the word before");
        assert_eq!(word_at(&r, 3), 0..7);
        assert_eq!(word_at(&r, 7), 0..7, "at a word's end, that word");
        assert_eq!(word_at(&r, 12), 11..12);
    }

    #[test]
    fn wrap_breaks_after_spaces_and_inside_long_words() {
        let breaks = |s: &str, cols| {
            let mut v = Vec::new();
            wrap(s.chars(), cols, |b| v.push(b));
            v
        };
        assert_eq!(
            breaks("hello world foo", 7),
            [6, 12],
            "\"hello \" \"world \" \"foo\""
        );
        assert_eq!(breaks("abcdefghij", 4), [4, 8], "a word longer than a row");
        assert_eq!(
            breaks("ab cdefghij", 4),
            [3, 7],
            "then the long word in pieces"
        );
        assert_eq!(breaks("abcd", 4), [0usize; 0], "exactly full: one row");
        assert_eq!(
            rows_of(rope("\tab\n").line(0), 4, 4),
            2,
            "a tab counts its columns"
        );
        assert_eq!(
            rows_of(rope("abcd\n").line(0), 4, 4),
            1,
            "the line break doesn't count"
        );
        let mut s = String::new();
        push_rows(&mut s, "cdef".chars(), 2, &[2, 4]);
        assert_eq!(s, "\ncd\nef", "breaks are columns of the whole line");
    }

    #[test]
    fn row_table_follows_edits_like_a_full_recount() {
        let recount = |d: &Doc, cols| {
            let mut row = 0;
            std::iter::once(0)
                .chain(d.rope.lines().map(|l| {
                    row += rows_of(l, cols, 4);
                    row
                }))
                .collect::<Vec<_>>()
        };
        let check = |d: &mut Doc, view: &mut View, what: &str| {
            sync(d, view, Some(10), 4);
            assert_eq!(view.wrap.as_ref().unwrap().starts, recount(d, 10), "{what}");
        };
        let mut d = doc(&"a long line of words\nshort\n\tx\n".repeat(4), 0, 0);
        let v = &mut View::default();
        check(&mut d, v, "first count");
        d.replace(0..0, "new words at the top\n", EditKind::Other);
        check(&mut d, v, "line inserted at the top");
        d.replace(5..40, "", EditKind::Other);
        check(&mut d, v, "across lines deleted");
        let len = d.len_chars();
        d.replace(len..len, "x\nyyyyyyyyyyyyyyyyyyyyyy", EditKind::Other);
        check(&mut d, v, "appended at the end");
        d.edit(
            vec![
                (2..3, "\n\n".into()),
                (20..30, String::new()),
                (50..51, "q".into()),
            ],
            EditKind::Other,
            Selection::cursor(0),
        );
        check(&mut d, v, "several ranges in one step");
        d.replace(3..3, "\n", EditKind::Other);
        d.replace(60..70, "", EditKind::Other);
        check(&mut d, v, "two edits before one count");
        d.undo();
        d.undo();
        check(&mut d, v, "undo");
        d.redo();
        check(&mut d, v, "redo");
        // A new width counts from the widths kept up to date through the edits above.
        sync(&mut d, v, Some(7), 4);
        assert_eq!(v.wrap.as_ref().unwrap().starts, recount(&d, 7), "narrower");

        let mut d = doc("one two three four", 0, 0);
        let v = &mut View::default();
        check(&mut d, v, "a line of two rows");
        let len = d.len_chars();
        d.replace(len..len, "\n", EditKind::Other);
        check(
            &mut d,
            v,
            "a line break at the end: the new empty line is one row",
        );
        let len = d.len_chars();
        d.replace(0..len, "", EditKind::Other);
        check(&mut d, v, "everything deleted");
    }

    fn style(insert_spaces: bool) -> Style {
        Style {
            font: FontId::monospace(12.0),
            tab_width: 4,
            insert_spaces,
            wrap: false,
            whitespace: false,
        }
    }

    fn doc(text: &str, anchor: usize, head: usize) -> Doc {
        let mut d = Doc::new(None);
        d.rope = rope(text);
        d.sel = Selection { anchor, head };
        d
    }

    #[test]
    fn tab_indents_selected_lines_and_shift_tab_undoes_it() {
        // Selection from inside line 1 to the start of line 3: lines 1 and 2 only.
        let mut d = doc("a\nb\n\nc", 1, 5);
        indent(&mut d, &style(true), false);
        assert_eq!(d.rope, "    a\n    b\n\nc", "the empty line isn't indented");
        assert_eq!(
            d.sel,
            Selection {
                anchor: 5,
                head: 13
            }
        );
        indent(&mut d, &style(true), true);
        assert_eq!(d.rope, "a\nb\n\nc");
        assert_eq!(d.sel, Selection { anchor: 1, head: 5 });
        d.undo();
        assert_eq!(d.rope, "    a\n    b\n\nc");
    }

    #[test]
    fn tab_at_the_cursor_goes_to_the_next_stop() {
        let mut d = doc("ab", 2, 2);
        indent(&mut d, &style(true), false);
        assert_eq!(d.rope, "ab  ");
        let mut d = doc("ab", 2, 2);
        indent(&mut d, &style(false), false);
        assert_eq!(d.rope, "ab\t");
        let mut d = doc("\tx", 2, 2);
        indent(&mut d, &style(false), true);
        assert_eq!(
            d.rope, "x",
            "Shift+Tab without a selection unindents the line"
        );
    }

    /// Runs the widget in a real egui context, fed with raw input events.
    struct Harness {
        ctx: egui::Context,
        doc: Doc,
        view: View,
        time: f64,
        wrap: bool,
        whitespace: bool,
    }

    impl Harness {
        fn new() -> Self {
            let mut h = Self {
                ctx: egui::Context::default(),
                doc: Doc::new(None),
                view: View::default(),
                time: 0.0,
                wrap: false,
                whitespace: false,
            };
            h.ctx.memory_mut(|m| m.request_focus(Self::id()));
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }

        fn id() -> Id {
            Id::unique("editor-test")
        }

        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.time += 1.0;
            let input = egui::RawInput {
                events,
                time: Some(self.time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                ..Default::default()
            };
            let (doc, view) = (&mut self.doc, &mut self.view);
            let style = Style {
                wrap: self.wrap,
                whitespace: self.whitespace,
                ..style(true)
            };
            let mut out = self.ctx.run_ui(input, |ui| {
                show(ui, Self::id(), 1, doc, view, &style, &[]);
            });
            // No renderer here to take the font atlas.
            out.textures_delta.clear();
            out
        }

        fn text(&self) -> String {
            self.doc.rope.to_string()
        }
    }

    fn key(key: Key, modifiers: egui::Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn text(s: &str) -> Event {
        Event::Text(s.into())
    }

    #[test]
    fn typing_indenting_undo_and_copy_through_real_input() {
        let none = egui::Modifiers::NONE;
        let mut h = Harness::new();
        h.frame(vec![
            text("fn main() {"),
            key(Key::Enter, none),
            text("    x"),
        ]);
        h.frame(vec![key(Key::Enter, none), text("y")]);
        assert_eq!(
            h.text(),
            "fn main() {\n    x\n    y",
            "Enter keeps the indentation"
        );

        h.frame(vec![key(Key::Z, egui::Modifiers::COMMAND)]);
        assert_eq!(h.text(), "fn main() {\n    x\n    ");

        // Smart Home: the cursor sits at the indentation, so Shift+Home selects it.
        let out = h.frame(vec![key(Key::Home, egui::Modifiers::SHIFT), Event::Copy]);
        assert_eq!(h.doc.selected_text(), "    ");
        assert!(
            out.platform_output
                .commands
                .contains(&egui::OutputCommand::CopyText("    ".into()))
        );
        assert!(
            out.platform_output.ime.is_some(),
            "IME follows the focused editor"
        );

        // Arrows and Backspace; Tab doesn't move the focus away.
        h.frame(vec![
            key(Key::ArrowUp, none),
            key(Key::End, none),
            key(Key::Backspace, none),
            key(Key::Tab, none),
            text("z"),
        ]);
        assert_eq!(
            h.text(),
            "fn main() {\n        z\n    ",
            "Tab goes to the next stop"
        );
    }

    #[test]
    fn clicks_place_the_cursor_and_double_click_selects_a_word() {
        let mut h = Harness::new();
        h.frame(vec![text("alpha beta\nsecond line")]);
        let row_h = h.ctx.fonts_mut(|f| f.row_height(&style(true).font));
        let press = |pos: Pos2, pressed: bool| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Far right of the first line: its end.
        let end_of_first = pos2(700.0, row_h * 0.5);
        h.frame(vec![Event::PointerMoved(end_of_first)]);
        h.frame(vec![press(end_of_first, true)]);
        h.frame(vec![press(end_of_first, false)]);
        assert_eq!(h.doc.sel, Selection::cursor(10));
        h.frame(vec![text("!")]);
        assert_eq!(h.text(), "alpha beta!\nsecond line");

        // Two presses at the same place: the word there (x = just past the gutter).
        let on_second = pos2(60.0, row_h * 1.5);
        h.frame(vec![Event::PointerMoved(on_second)]);
        for _ in 0..2 {
            h.time -= 0.9; // keep the presses within the double-click time
            h.frame(vec![press(on_second, true)]);
            h.time -= 0.9;
            h.frame(vec![press(on_second, false)]);
        }
        assert_eq!(h.doc.selected_text(), "second");
    }

    #[test]
    fn wrapped_lines_take_several_rows_for_arrows_clicks_and_edits() {
        let (none, ctrl) = (egui::Modifiers::NONE, egui::Modifiers::COMMAND);
        let mut h = Harness::new();
        h.wrap = true;
        let long = "word ".repeat(60);
        h.frame(vec![text(&format!("{long}\nnext"))]);
        let w = h.view.wrap.as_ref().unwrap();
        let (cols, starts) = (w.cols, w.starts.clone());
        let mut breaks = Vec::new();
        wrap(long.chars(), cols, |b| breaks.push(b));
        assert!(
            breaks.len() >= 2,
            "300 columns wrap at 800 px: {cols} per row"
        );
        assert_eq!(starts, [0, breaks.len() + 1, breaks.len() + 2]);

        // Down goes through the rows of the long line, then to the next line.
        h.frame(vec![key(Key::Home, ctrl), key(Key::ArrowDown, none)]);
        assert_eq!(h.doc.sel.head, breaks[0]);
        h.frame(vec![key(Key::ArrowDown, none)]);
        assert_eq!(h.doc.sel.head, breaks[1]);
        let to_next = vec![key(Key::ArrowDown, none); breaks.len() - 1];
        h.frame(to_next);
        assert_eq!(h.doc.sel.head, long.len() + 1, "start of \"next\"");
        // Selecting across rows draws (row by row) without trouble.
        h.frame(vec![key(Key::ArrowUp, egui::Modifiers::SHIFT)]);

        // Clicks land in the row they hit: past the end of the long line's second row, and
        // on the line below it.
        let row_h = h.ctx.fonts_mut(|f| f.row_height(&style(true).font));
        let press = |pos: Pos2, pressed: bool| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: none,
        };
        let click = |h: &mut Harness, pos: Pos2| {
            h.time += 1.0;
            h.frame(vec![Event::PointerMoved(pos)]);
            h.frame(vec![press(pos, true)]);
            h.frame(vec![press(pos, false)]);
        };
        click(&mut h, pos2(790.0, row_h * 1.5));
        assert_eq!(
            h.doc.sel.head, breaks[1],
            "right of row 2: where row 3 starts"
        );
        click(&mut h, pos2(790.0, row_h * (starts[1] as f32 + 0.5)));
        assert_eq!(h.doc.sel.head, h.doc.len_chars(), "end of \"next\"");

        // A full row typed at the top: the long line gets one more row, and the rows below
        // move down.
        h.frame(vec![key(Key::Home, ctrl), text(&"z".repeat(cols))]);
        let starts = &h.view.wrap.as_ref().unwrap().starts;
        assert_eq!(starts[1], breaks.len() + 2);
        assert_eq!(starts.len(), 3);
    }

    #[test]
    fn several_carets_type_delete_move_copy_paste_and_undo_together() {
        let (none, ctrl) = (egui::Modifiers::NONE, egui::Modifiers::COMMAND);
        let mut h = Harness::new();
        h.frame(vec![text("one\ntwo\nthree")]);
        let others = vec![Selection::cursor(4), Selection::cursor(8)];
        h.doc.set_carets(Selection::cursor(0), others);

        h.frame(vec![text("> ")]);
        assert_eq!(h.text(), "> one\n> two\n> three");
        h.frame(vec![key(Key::Backspace, none)]);
        assert_eq!(h.text(), ">one\n>two\n>three");
        h.frame(vec![key(Key::End, none), text("!")]);
        assert_eq!(
            h.text(),
            ">one!\n>two!\n>three!",
            "each caret to its own line end"
        );
        h.frame(vec![key(Key::Z, ctrl)]);
        assert_eq!(h.text(), ">one\n>two\n>three");
        assert_eq!(h.doc.others.len(), 2, "undo brings the carets back too");

        // Copy joins the selections with line breaks; a paste with as many lines as carets
        // gives each caret its own line.
        let out = h.frame(vec![key(Key::Home, egui::Modifiers::SHIFT), Event::Copy]);
        let copied = egui::OutputCommand::CopyText(">one\n>two\n>three".into());
        assert!(out.platform_output.commands.contains(&copied));
        h.frame(vec![Event::Paste("a\nb\nc".into())]);
        assert_eq!(h.text(), "a\nb\nc");
        h.frame(vec![Event::Paste("x".into())]);
        assert_eq!(
            h.text(),
            "ax\nbx\ncx",
            "otherwise each caret gets all of it"
        );

        // Up moves every caret; two that meet become one (at the start of the text).
        h.frame(vec![key(Key::ArrowUp, none), key(Key::ArrowUp, none)]);
        assert_eq!(h.doc.sel, Selection::cursor(0));
        assert_eq!(h.doc.others, [Selection::cursor(2)]);
        h.frame(vec![key(Key::Escape, none)]);
        assert!(h.doc.others.is_empty(), "Esc goes back to one caret");
    }

    #[test]
    fn ctrl_click_adds_and_removes_carets_and_ctrl_shift_click_makes_a_column() {
        let mut h = Harness::new();
        h.frame(vec![text("alpha\nb\ngamma")]);
        let font = style(true).font;
        let (row_h, char_w) = h
            .ctx
            .fonts_mut(|f| (f.row_height(&font), f.glyph_width(&font, ' ')));
        // Where the text starts: after the gutter (3 digits, a half on each side, the fold
        // markers' 1.5) and PAD.
        let x0 = 6.0 * char_w + PAD;
        let at = |line: usize, col: usize| {
            pos2(
                x0 + (col as f32 + 0.2) * char_w,
                row_h * (line as f32 + 0.5),
            )
        };
        let click = |h: &mut Harness, mods, pos| {
            let press = |pressed| Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: mods,
            };
            h.frame(vec![
                Event::ModifiersChanged(mods),
                Event::PointerMoved(pos),
            ]);
            h.frame(vec![press(true)]);
            h.frame(vec![press(false)]);
            h.frame(vec![Event::ModifiersChanged(egui::Modifiers::NONE)]);
        };
        let ctrl = egui::Modifiers::COMMAND;

        click(&mut h, egui::Modifiers::NONE, at(0, 2));
        assert_eq!(h.doc.sel, Selection::cursor(2));
        click(&mut h, ctrl, at(2, 3));
        assert_eq!(
            h.doc.sel,
            Selection::cursor(11),
            "the new caret is the main one"
        );
        assert_eq!(h.doc.others, [Selection::cursor(2)]);
        click(&mut h, ctrl, at(2, 3));
        assert_eq!(
            h.doc.sel,
            Selection::cursor(2),
            "Ctrl+click on a caret removes it"
        );
        assert!(h.doc.others.is_empty());

        // From the caret's line (1) to line 3, all in column 4; "b" is too short.
        click(&mut h, ctrl | egui::Modifiers::SHIFT, at(2, 4));
        assert_eq!(h.doc.sel, Selection::cursor(12));
        assert_eq!(h.doc.others, [Selection::cursor(4), Selection::cursor(7)]);
        h.frame(vec![text("X")]);
        assert_eq!(h.text(), "alphXa\nbX\ngammXa");

        click(&mut h, egui::Modifiers::NONE, at(0, 0));
        assert!(
            h.doc.others.is_empty(),
            "a plain click goes back to one caret"
        );
    }

    #[test]
    fn occurrences_are_char_ranges() {
        assert_eq!(occurrences("é x é xé", "é"), [0..1, 4..5, 7..8]);
        assert_eq!(occurrences("aaaa", "aa"), [0..2, 2..4], "not overlapping");
        assert!(occurrences("abc", "x").is_empty());
    }

    #[test]
    fn blocks_fold_by_indentation() {
        let r = rope("fn a() {\n    x\n\n    if y {\n\t\tz\n    }\n}\nlast\n  tail");
        assert!(foldable(&r, 0, 4));
        assert_eq!(
            fold_end(&r, 0, 4),
            Some(5),
            "up to the deepest line before the closing brace"
        );
        assert_eq!(
            fold_end(&r, 3, 4),
            Some(4),
            "tabs count their columns (8 here)"
        );
        assert!(!foldable(&r, 1, 4), "the next line isn't indented further");
        assert!(!foldable(&r, 2, 4), "a blank line doesn't fold");
        assert_eq!(fold_end(&r, 7, 4), Some(8), "to the end of the text");
        assert_eq!(fold_end(&r, 8, 4), None);
    }

    #[test]
    fn folding_by_levels_starts_deepest_and_opening_outermost() {
        // Blocks at lines 0 (two levels deep), 1, 5 (one level, a leaf).
        let text = "a {\n  b {\n    c\n  }\n}\nd {\n  e\n}\n";
        let mut d = Doc::new(None);
        d.rope = rope(text);
        d.select(Selection::cursor(text.find('c').unwrap()));
        let mut v = View::default();
        let folds = |v: &View| v.folds.iter().copied().collect::<Vec<_>>();

        fold_level(&mut d, &mut v, 4);
        assert_eq!(folds(&v), [1, 5], "the innermost blocks first");
        assert_eq!(
            d.rope.char_to_line(d.sel.head),
            1,
            "the caret out of the folded block"
        );
        fold_level(&mut d, &mut v, 4);
        assert_eq!(folds(&v), [0, 1, 5], "then the block around them");
        fold_level(&mut d, &mut v, 4);
        assert_eq!(folds(&v), [0, 1, 5], "nothing more to fold");

        unfold_level(&mut d, &mut v, 4);
        assert_eq!(
            folds(&v),
            [1],
            "the folds on screen open; the one inside stays"
        );
        unfold_all(&mut d, &mut v, 4);
        assert!(v.folds.is_empty());
        fold_all(&mut d, &mut v, 4);
        assert_eq!(folds(&v), [0, 1, 5]);
        assert_eq!(v.hidden, [1..4, 6..7]);
    }

    #[test]
    fn folding_hides_a_block_until_a_caret_goes_into_it() {
        let none = egui::Modifiers::NONE;
        let mut h = Harness::new();
        h.frame(vec![text("top\n{\n  a\n  b\n}\nend")]);
        let font = style(true).font;
        let (row_h, char_w) = h
            .ctx
            .fonts_mut(|f| (f.row_height(&font), f.glyph_width(&font, ' ')));
        // The fold markers' column: the end of the gutter (6 chars wide).
        let marker = |line: usize| pos2(5.25 * char_w, row_h * (line as f32 + 0.5));
        let click = |h: &mut Harness, pos| {
            let press = |pressed| Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: none,
            };
            h.time += 1.0;
            h.frame(vec![Event::PointerMoved(pos)]);
            h.frame(vec![press(true)]);
            h.frame(vec![press(false)]);
        };

        // A hand over a fold marker, an arrow over the rest of the gutter, else a text cursor.
        let cursor = |h: &mut Harness, pos| {
            h.frame(vec![Event::PointerMoved(pos)]);
            h.frame(vec![]).platform_output.cursor_icon
        };
        assert_eq!(cursor(&mut h, marker(1)), CursorIcon::PointingHand);
        assert_eq!(
            cursor(&mut h, marker(2)),
            CursorIcon::Default,
            "no marker on \"  a\""
        );
        assert_eq!(
            cursor(&mut h, pos2(char_w, row_h * 1.5)),
            CursorIcon::Default
        );
        assert_eq!(cursor(&mut h, pos2(400.0, row_h * 1.5)), CursorIcon::Text);

        // A caret in the block (at the end of "  a") moves to the end of the line that folds.
        h.doc.select(Selection::cursor(9));
        click(&mut h, marker(1));
        assert_eq!(
            h.doc.sel,
            Selection::cursor(5),
            "from inside the block to the end of the opening line"
        );
        assert!(h.view.is_hidden(2) && h.view.is_hidden(3) && !h.view.is_hidden(4));
        assert_eq!(h.view.total_rows(6), 4);
        h.frame(vec![key(Key::ArrowDown, none)]);
        assert_eq!(
            h.doc.rope.char_to_line(h.doc.sel.head),
            4,
            "Down steps over the block"
        );

        // Typing above moves the fold along; the click on the line below the fold still
        // lands on "end".
        h.frame(vec![
            key(Key::Home, egui::Modifiers::COMMAND),
            text("new\n"),
        ]);
        assert!(
            h.view.is_hidden(3) && h.view.is_hidden(4),
            "moved down a line"
        );
        click(&mut h, pos2(400.0, row_h * 4.5));
        assert_eq!(h.doc.rope.char_to_line(h.doc.sel.head), 6);

        // Right from the end of "{" goes into the block, which opens.
        h.doc.select(Selection::cursor(9));
        h.frame(vec![key(Key::ArrowRight, none)]);
        assert!(!h.view.is_hidden(3), "opened");
        assert_eq!(h.view.total_rows(7), 7);

        // With word wrap the same rows hide.
        h.wrap = true;
        click(&mut h, marker(2));
        assert_eq!(h.view.total_rows(7), 5);
    }

    #[test]
    fn wheel_scrolling_stays_put_when_the_ime_reports_nothing() {
        // Where the cursor is on screen once scrolling (smooth, over several frames) settles.
        let cursor_y_after = |h: &mut Harness, events| {
            h.frame(events);
            for _ in 0..8 {
                h.frame(vec![]);
            }
            h.frame(vec![])
                .platform_output
                .ime
                .unwrap()
                .cursor_rect
                .min
                .y
        };
        let mut h = Harness::new();
        cursor_y_after(&mut h, vec![text(&"line\n".repeat(500))]);
        let top = cursor_y_after(&mut h, vec![key(Key::Home, egui::Modifiers::COMMAND)]);
        assert!(top.abs() < 1.0, "Ctrl+Home shows the top: {top}");
        h.frame(vec![Event::PointerMoved(pos2(400.0, 300.0))]);
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -2000.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        };
        let scrolled = cursor_y_after(&mut h, vec![wheel]);
        assert!(
            scrolled < top - 1000.0,
            "the wheel scrolled the cursor away: {scrolled}"
        );
        // On Wayland every move of the IME cursor area is answered with an empty composition.
        let empty = Event::Ime(ImeEvent::Preedit {
            text: String::new(),
            active_range_chars: None,
        });
        assert_eq!(
            cursor_y_after(&mut h, vec![empty]),
            scrolled,
            "no jump back to the cursor"
        );
    }

    #[test]
    fn ime_composition_and_read_only() {
        let mut h = Harness::new();
        h.frame(vec![Event::Ime(ImeEvent::Preedit {
            text: "ka".into(),
            active_range_chars: None,
        })]);
        assert_eq!(h.text(), "", "a composition isn't text yet");
        h.frame(vec![Event::Ime(ImeEvent::Commit("か".into()))]);
        assert_eq!(h.text(), "か");

        h.doc.read_only = Some("test".into());
        h.frame(vec![
            text("z"),
            key(Key::Backspace, egui::Modifiers::NONE),
            Event::Paste("p".into()),
        ]);
        assert_eq!(h.text(), "か", "read-only documents ignore edits");
    }

    #[test]
    fn backspace_in_indentation_goes_to_the_previous_stop() {
        let r = rope("      x");
        assert_eq!(backspace_width(&r, 6, &style(true)), 2);
        assert_eq!(backspace_width(&r, 4, &style(true)), 4);
        assert_eq!(
            backspace_width(&r, 7, &style(true)),
            1,
            "after text: one char"
        );
        assert_eq!(backspace_width(&r, 6, &style(false)), 1);
    }

    #[test]
    fn show_whitespace_marks_spaces_tabs_and_line_ends() {
        fn collect(
            shape: &egui::Shape,
            dots: &mut usize,
            segs: &mut usize,
            tags: &mut Vec<String>,
        ) {
            match shape {
                egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, dots, segs, tags)),
                egui::Shape::Circle(_) => *dots += 1,
                egui::Shape::LineSegment { .. } => *segs += 1,
                egui::Shape::Text(t) if matches!(t.galley.text(), "LF" | "CRLF") => {
                    tags.push(t.galley.text().to_owned())
                }
                _ => {}
            }
        }
        let count = |h: &mut Harness| {
            let (mut dots, mut segs, mut tags) = (0, 0, Vec::new());
            for s in h.frame(vec![]).shapes {
                collect(&s.shape, &mut dots, &mut segs, &mut tags);
            }
            (dots, segs, tags)
        };
        let mut h = Harness::new();
        h.doc.rope = rope("a b\tc\nd e");
        assert_eq!(count(&mut h), (0, 0, vec![]), "off: no marks");
        h.whitespace = true;
        let (dots, segs, tags) = count(&mut h);
        assert_eq!(dots, 2, "one dot per space");
        assert_eq!(segs, 3, "one arrow (shaft and two head strokes) per tab");
        assert_eq!(tags, ["LF"], "the last line has no line ending");
        h.doc.eol = crate::doc::LineEnding::Crlf;
        assert_eq!(count(&mut h).2, ["CRLF"], "shows what saving writes");
    }
}
