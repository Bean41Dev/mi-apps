//! The editor widget. Only the visible lines are laid out and drawn, so the cost of a frame
//! doesn't grow with the size of the file. Handles keyboard, mouse, clipboard and IME input.
//!
//! Word wrap counts columns: the editor font is monospace, so a screen row holds a fixed
//! number of chars, and the rows of every line can be counted without laying them out.

use std::ops::Range;
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, Event, EventFilter, FontId, Galley, Id, ImeEvent, Key, Pos2,
    Rect, Sense, Ui, pos2, text::CCursor, vec2,
};
use ropey::{Rope, RopeSlice};

use crate::doc::{Doc, EditKind, Selection};
use crate::highlight::{Highlight, Span};

pub struct Style {
    pub font: FontId,
    pub tab_width: usize,
    pub insert_spaces: bool,
    /// Wrap long lines at the window's width.
    pub wrap: bool,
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
    /// Screen rows of the lines while wrapping.
    wrap: Option<Wrap>,
}

/// Where each line starts on screen when long lines wrap at `cols` columns: `starts[i]` is
/// the first row of line `i`, and the last entry is the total.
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
            Some(w) => w.starts.partition_point(|&s| s <= row) - 1,
        }
        .min(n_lines - 1);
        (line, row - self.line_row(line))
    }
}

/// Catches up with changes to the text (from the editor or elsewhere: find bar, reload) and
/// to the wrap width. Runs before anything reads the rows, and after every edit.
fn sync(doc: &mut Doc, view: &mut View, cols: Option<usize>, tab_width: usize) {
    let changed = doc.take_changed();
    let rope = &doc.rope;
    // The first changed line, and the first line after it that is unchanged: one whose line
    // break before it is in the unchanged tail.
    let changed = changed.map(|(from, tail)| {
        let len = rope.len_chars();
        let line = rope.char_to_line(from.min(len));
        (line, rope.char_to_line(len - tail.min(len)) + 1)
    });
    if let Some((line, _)) = changed {
        view.highlight.invalidate_from(line);
    }
    let Some(cols) = cols else {
        view.wrap = None;
        return;
    };
    let rows = |width: usize, line: usize| {
        if width <= cols {
            1
        } else {
            rows_of(rope.line(line), cols, tab_width)
        }
    };
    let w = view.wrap.get_or_insert_with(Wrap::default);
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
        let mut row = 0;
        let counted = w.widths.iter().enumerate().map(|(i, &width)| {
            row += rows(width, i);
            row
        });
        w.starts = std::iter::once(0).chain(counted).collect();
    }
}

/// Space between the line numbers and the text.
const PAD: f32 = 8.0;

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
    let gutter_w = |n_lines: usize| (n_lines.to_string().len().max(3) as f32 + 1.5) * char_w;
    // One column spare for the cursor after a full row.
    let wrap = style.wrap.then(|| {
        let text_w = ui.available_width() - gutter_w(doc.rope.len_lines()) - PAD;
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

    let n_lines = doc.rope.len_lines();
    let gutter_w = gutter_w(n_lines);

    egui::ScrollArea::both()
        .id_salt(("editor", tab))
        .auto_shrink(false)
        // Bringing the cursor into view (find results, Go to line, paging) jumps instead of
        // egui's default animation. The mouse wheel keeps its own smooth scrolling.
        .animated(false)
        .show_viewport(ui, |ui, viewport| {
            view.page_lines = ((viewport.height() / row_h) as usize).max(1);
            let total_rows = view.total_rows(n_lines);
            let width = match wrap {
                Some(_) => viewport.width(),
                // At least the view, so clicks right of or below the text still land.
                None => {
                    (gutter_w + PAD + (view.max_cols as f32 + 4.0) * char_w).max(viewport.width())
                }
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

            on_pointer(ui, doc, view, &metrics, &response, text_origin, clip);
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
            let sel = doc.sel.range();
            let head_line = doc.rope.char_to_line(doc.sel.head);
            let text_color = visuals.text_color();
            let match_color = visuals.warn_fg_color.gamma_multiply(0.3);
            let mut cursor_rect = None;
            for line in first..end {
                let top = pos2(text_origin.x, line_y(view, line));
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

                if line == head_line && sel.is_empty() {
                    let full = Rect::from_min_size(
                        pos2(clip.min.x, top.y),
                        vec2(clip.width(), laid.galley.size().y.max(row_h)),
                    );
                    painter.rect_filled(full, 0.0, visuals.faint_bg_color);
                }
                let from = matches.partition_point(|m| m.end <= start);
                for m in matches[from..].iter().take_while(|m| m.start <= line_end) {
                    for r in span(m) {
                        painter.rect_filled(r, 2.0, match_color);
                    }
                }
                for r in span(&sel) {
                    painter.rect_filled(r, 0.0, visuals.selection.bg_fill);
                }
                painter.galley(top, laid.galley.clone(), text_color);
                if line == head_line {
                    let p = pos_at(doc.sel.head);
                    cursor_rect = Some(Rect::from_min_size(p, vec2(2.0, row_h)));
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
            for line in first..end {
                let color = if line == head_line {
                    text_color
                } else {
                    visuals.weak_text_color()
                };
                let pos = pos2(gutter.max.x - char_w * 0.5, line_y(view, line));
                painter.text(pos, Align2::RIGHT_TOP, line + 1, font.clone(), color);
            }
        });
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
        let d = display_col(line, col, tab_width);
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

/// A line without its line break.
fn line_text(rope: &Rope, line: usize) -> RopeSlice<'_> {
    trim_eol(rope.line(line))
}

fn trim_eol(text: RopeSlice) -> RopeSlice {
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

fn on_pointer(
    ui: &Ui,
    doc: &mut Doc,
    view: &mut View,
    metrics: &Metrics,
    response: &egui::Response,
    origin: Pos2,
    clip: Rect,
) {
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
    }
    let (pressed, pos, time, shift) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.interact_pos(),
            i.time,
            i.modifiers.shift,
        )
    });
    let Some(pos) = pos else { return };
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
        doc.sel = match count {
            1 if shift => Selection {
                anchor: doc.sel.anchor,
                head: at,
            },
            1 => Selection::cursor(at),
            2 => {
                let r = word_at(&doc.rope, at);
                Selection {
                    anchor: r.start,
                    head: r.end,
                }
            }
            _ => {
                let line = doc.rope.char_to_line(at);
                let end = if line + 1 < doc.rope.len_lines() {
                    doc.rope.line_to_char(line + 1)
                } else {
                    doc.len_chars()
                };
                Selection {
                    anchor: doc.rope.line_to_char(line),
                    head: end,
                }
            }
        };
        doc.break_undo_group();
        view.preferred_x = None;
    } else if response.dragged() && view.clicks.0 == 1 {
        doc.sel.head = metrics.hit(ui, &doc.rope, view, origin, pos);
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
        Event::Paste(text) if editable => {
            insert(doc, view, &text.replace("\r\n", "\n"), EditKind::Other)
        }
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
                if !doc.sel.is_empty() {
                    doc.replace_selection("", EditKind::Other);
                }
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

fn insert(doc: &mut Doc, view: &mut View, text: &str, kind: EditKind) {
    doc.replace_selection(text, kind);
    view.reveal();
}

pub fn copy(ctx: &egui::Context, doc: &Doc) {
    if !doc.sel.is_empty() {
        ctx.copy_text(doc.selected_text());
    }
}

pub fn cut(ctx: &egui::Context, doc: &mut Doc) {
    if !doc.sel.is_empty() && doc.read_only.is_none() {
        copy(ctx, doc);
        doc.replace_selection("", EditKind::Other);
    }
}

pub fn select_all(doc: &mut Doc) {
    doc.sel = Selection {
        anchor: 0,
        head: doc.len_chars(),
    };
}

/// Moves the cursor to the start of `line` (0-based).
pub fn go_to_line(doc: &mut Doc, view: &mut View, line: usize) {
    let line = line.min(doc.rope.len_lines() - 1);
    doc.sel = Selection::cursor(doc.rope.line_to_char(line));
    doc.break_undo_group();
    view.reveal();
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
    let sel = doc.sel;
    let head = sel.head;
    let rope = &doc.rope;
    let target = match key {
        Key::ArrowLeft if !shift && !sel.is_empty() => Some(sel.range().start),
        Key::ArrowRight if !shift && !sel.is_empty() => Some(sel.range().end),
        Key::ArrowLeft if word => Some(word_left(rope, head)),
        Key::ArrowRight if word => Some(word_right(rope, head)),
        Key::ArrowLeft => Some(head.saturating_sub(1)),
        Key::ArrowRight => Some((head + 1).min(rope.len_chars())),
        Key::Home if word => Some(0),
        Key::End if word => Some(rope.len_chars()),
        Key::Home => {
            let start = rope.line_to_char(rope.char_to_line(head));
            let indent = start + leading_whitespace(line_text(rope, rope.char_to_line(head)));
            Some(if head == indent { start } else { indent })
        }
        Key::End => {
            let line = rope.char_to_line(head);
            Some(rope.line_to_char(line) + line_text(rope, line).len_chars())
        }
        _ => None,
    };
    if let Some(at) = target {
        move_to(doc, view, at, shift);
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
        Key::Escape => doc.sel = Selection::cursor(head),
        _ if !editable => {}
        Key::Backspace | Key::Delete if !sel.is_empty() => {
            doc.replace_selection("", EditKind::Other);
            view.reveal();
        }
        Key::Backspace if head > 0 => {
            let start = if word {
                word_left(rope, head)
            } else {
                head - backspace_width(rope, head, style)
            };
            doc.replace(start..head, "", EditKind::Deleting);
            view.reveal();
        }
        Key::Delete if head < rope.len_chars() => {
            let end = if word {
                word_right(rope, head)
            } else {
                head + 1
            };
            doc.replace(head..end, "", EditKind::Deleting);
            view.reveal();
        }
        Key::Enter => {
            // Carry the indentation over, but not past the cursor.
            let line = rope.char_to_line(sel.range().start);
            let start = rope.line_to_char(line);
            let indent_len =
                leading_whitespace(line_text(rope, line)).min(sel.range().start - start);
            let indent = rope.slice(start..start + indent_len).to_string();
            doc.break_undo_group();
            insert(doc, view, &format!("\n{indent}"), EditKind::Other);
        }
        Key::Tab => indent(doc, style, shift),
        _ => {}
    }
}

fn move_to(doc: &mut Doc, view: &mut View, at: usize, extend: bool) {
    if extend {
        doc.sel.head = at;
    } else {
        doc.sel = Selection::cursor(at);
    }
    doc.break_undo_group();
    view.reveal();
}

fn vertical(
    ui: &Ui,
    doc: &mut Doc,
    view: &mut View,
    metrics: &Metrics,
    lines: isize,
    extend: bool,
) {
    // Screen rows: through the rows of a wrapped line too.
    let rope = &doc.rope;
    let n_lines = rope.len_lines();
    let (x, row_in_line) = metrics.pos_of(ui, rope, doc.sel.head);
    let row = view.line_row(rope.char_to_line(doc.sel.head)) + row_in_line;
    let target = row
        .saturating_add_signed(lines)
        .min(view.total_rows(n_lines) - 1);
    let at = if target == row && lines < 0 {
        0
    } else if target == row {
        rope.len_chars()
    } else {
        let x = *view.preferred_x.get_or_insert(x);
        let (line, row) = view.row_line(target, n_lines);
        rope.line_to_char(line) + metrics.col_at(ui, rope, line, row, x)
    };
    let x = view.preferred_x;
    move_to(doc, view, at, extend);
    view.preferred_x = x;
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

/// Tab: indent at the cursor, or every selected line when the selection spans lines.
/// Shift+Tab: unindent the selected lines.
fn indent(doc: &mut Doc, style: &Style, outdent: bool) {
    let rope = &doc.rope;
    let range = doc.sel.range();
    let first = rope.char_to_line(range.start);
    let mut last = rope.char_to_line(range.end);
    // A selection ending at the start of a line doesn't include that line.
    if last > first && range.end == rope.line_to_char(last) {
        last -= 1;
    }
    let unit = if style.insert_spaces {
        " ".repeat(style.tab_width)
    } else {
        "\t".to_owned()
    };
    if !outdent && first == last {
        let line_start = rope.line_to_char(first);
        let col = display_col(
            line_text(rope, first),
            range.start - line_start,
            style.tab_width,
        );
        let text = if style.insert_spaces {
            " ".repeat(style.tab_width - col % style.tab_width)
        } else {
            unit
        };
        doc.replace_selection(&text, EditKind::Other);
        return;
    }
    let edits: Vec<(Range<usize>, String)> = (first..=last)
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
    let map = |p: usize| map_pos(p, &edits);
    let after = Selection {
        anchor: map(doc.sel.anchor),
        head: map(doc.sel.head),
    };
    doc.edit(edits, EditKind::Other, after);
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
        assert_eq!(breaks("abcd", 4), [], "exactly full: one row");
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
    }

    impl Harness {
        fn new() -> Self {
            let mut h = Self {
                ctx: egui::Context::default(),
                doc: Doc::new(None),
                view: View::default(),
                time: 0.0,
                wrap: false,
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
}
