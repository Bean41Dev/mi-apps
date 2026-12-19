//! Compare two tabs side by side: the lines that differ are marked, and empty rows line the
//! same text up on both sides, which scroll together. The sides are the tabs' own documents,
//! so editing here edits them; Save saves the side last clicked or typed in.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Id};
use ropey::{Rope, RopeSlice};
use similar::{Algorithm, DiffOp};

use crate::doc::Doc;
use crate::editor::{self, Diff, Style, View};
use crate::highlight::Highlight;

/// Translucent, so they work on light and dark backgrounds (premultiplied alpha).
const REMOVED: Color32 = Color32::from_rgba_premultiplied(45, 14, 14, 50);
const ADDED: Color32 = Color32::from_rgba_premultiplied(12, 37, 18, 50);
const CHANGED: Color32 = Color32::from_rgba_premultiplied(15, 28, 50, 55);
const FILLER: Color32 = Color32::from_rgba_premultiplied(12, 12, 12, 24);

pub struct CompareTab {
    pub name: String,
    /// The tabs compared, left and right.
    pub sides: [u64; 2],
    /// Ids that keep each side's scroll position.
    panes: [u64; 2],
    pub views: [View; 2],
    /// The side last clicked or typed in.
    pub focus: usize,
    /// The text versions the marks are of, and the diff working out newer ones.
    diffed: Option<[u64; 2]>,
    job: Latest<[u64; 2], ([Diff; 2], usize)>,
    /// How many places differ.
    pub differences: usize,
}

impl CompareTab {
    /// `panes`: two ids no tab uses.
    pub fn new(name: String, sides: [u64; 2], panes: [u64; 2], docs: [&Doc; 2]) -> Self {
        let view = |doc: &Doc| View::new(0, Highlight::for_file(doc.path.as_deref(), &doc.rope));
        Self {
            name,
            sides,
            panes,
            views: docs.map(view),
            focus: 0,
            diffed: None,
            job: Latest::default(),
            differences: 0,
        }
    }
}

/// Works something out on a thread for the newest version of the text, one at a time: the
/// result of an older version stays in use until the newer one is done.
pub struct Latest<K, T> {
    running: Option<(K, Receiver<T>)>,
}

impl<K, T> Default for Latest<K, T> {
    fn default() -> Self {
        Self { running: None }
    }
}

impl<K: Copy + Send + 'static, T: Send + 'static> Latest<K, T> {
    /// The finished result, with the version it's of.
    pub fn poll(&mut self) -> Option<(K, T)> {
        let (key, rx) = self.running.as_ref()?;
        let result = match rx.try_recv() {
            Ok(result) => Some((*key, result)),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.running = None;
        result
    }

    /// Starts `work` for version `key` unless one is running; repaints when it's done.
    pub fn start(
        &mut self,
        key: K,
        ctx: &egui::Context,
        work: impl FnOnce() -> T + Send + 'static,
    ) {
        if self.running.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if tx.send(work()).is_ok() {
                ctx.request_repaint();
            }
        });
        self.running = Some((key, rx));
    }
}

/// The editor id of side `k`, under the editor's `base` id.
pub fn pane_id(base: Id, k: usize) -> Id {
    base.with(("compare", k))
}

/// Both sides, under their tabs' titles. `base`: the editor's id.
pub fn show(
    ui: &mut egui::Ui,
    cmp: &mut CompareTab,
    mut docs: [&mut Doc; 2],
    titles: [String; 2],
    style: &Style,
    base: Id,
) {
    if let Some((versions, (diffs, differences))) = cmp.job.poll() {
        for (view, diff) in cmp.views.iter_mut().zip(diffs) {
            view.set_diff(diff);
        }
        (cmp.diffed, cmp.differences) = (Some(versions), differences);
    }
    let versions = [docs[0].version, docs[1].version];
    if cmp.diffed != Some(versions) {
        let (a, b) = (docs[0].rope.clone(), docs[1].rope.clone());
        cmp.job.start(versions, ui.ctx(), move || diff(&a, &b));
    }
    let summary = match cmp.differences {
        0 => "No differences".to_owned(),
        1 => "1 difference".to_owned(),
        n => format!("{n} differences"),
    };
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| ui.weak(summary));
    ui.columns(2, |columns| {
        for (k, ui) in columns.iter_mut().enumerate() {
            let doc = &mut *docs[k];
            let dot = if doc.is_dirty() { "● " } else { "" };
            let title = egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(8, 2))
                .show(ui, |ui| ui.strong(format!("{dot}{}", titles[k])))
                .inner;
            if let Some(path) = &doc.path {
                title.on_hover_text(path.display().to_string());
            }
            // A side scrolled by the user takes the other along (the left one on the next
            // frame); a side that was just made to follow doesn't.
            let (view, other) = match k {
                0 => {
                    let [a, b] = &mut cmp.views;
                    (a, b)
                }
                _ => {
                    let [a, b] = &mut cmp.views;
                    (b, a)
                }
            };
            let (before, following) = (view.offset, view.scroll_to.is_some());
            let id = pane_id(base, k);
            editor::show(ui, id, cmp.panes[k], doc, view, style, &[]);
            if !following && view.offset != before {
                other.scroll_to = Some(view.offset);
                ui.ctx().request_repaint();
            }
            if ui.memory(|m| m.has_focus(id)) {
                cmp.focus = k;
            }
        }
    });
}

/// The marks of both sides, and how many places differ.
fn diff(a: &Rope, b: &Rope) -> ([Diff; 2], usize) {
    let (old, new) = (lines(a), lines(b));
    // Runs on a thread (see `Latest`); past this, huge files that differ a lot get a rougher
    // result (more lines marked than needed).
    let deadline = Some(Instant::now() + Duration::from_secs(2));
    let ops = similar::capture_diff_slices_deadline(Algorithm::Myers, &old, &new, deadline);
    let side = || Diff {
        pad: Vec::new(),
        lines: Vec::new(),
        filler: FILLER,
    };
    let [mut left, mut right] = [side(), side()];
    let mut differences = 0;
    for op in ops {
        match op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => {
                left.lines.push((old_index..old_index + old_len, REMOVED));
                add_pad(&mut right.pad, new_index, old_len);
            }
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => {
                right.lines.push((new_index..new_index + new_len, ADDED));
                add_pad(&mut left.pad, old_index, new_len);
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                left.lines.push((old_index..old_index + old_len, CHANGED));
                right.lines.push((new_index..new_index + new_len, CHANGED));
                if old_len > new_len {
                    add_pad(&mut right.pad, new_index + new_len, old_len - new_len);
                } else if new_len > old_len {
                    add_pad(&mut left.pad, old_index + old_len, new_len - old_len);
                }
            }
        }
        differences += 1;
    }
    ([left, right], differences)
}

/// The lines of `now` added or changed since `base`, and where lines were deleted.
pub fn changes(base: &Rope, now: &Rope) -> editor::Changes {
    let ([_, now_side], _) = diff(base, now);
    let bar = |c| {
        if c == ADDED {
            editor::ADDED
        } else {
            editor::CHANGED
        }
    };
    editor::Changes {
        lines: (now_side.lines.into_iter())
            .map(|(lines, c)| (lines, bar(c)))
            .collect(),
        deleted: now_side.pad.into_iter().map(|(line, _)| line).collect(),
    }
}

/// The lines of `rope` without their line breaks.
fn lines(rope: &Rope) -> Vec<RopeSlice<'_>> {
    rope.lines().map(editor::trim_eol).collect()
}

/// Empty rows before `line`; one entry per line, in order.
fn add_pad(pad: &mut Vec<(usize, usize)>, line: usize, rows: usize) {
    match pad.last_mut() {
        Some(last) if last.0 == line => last.1 += rows,
        _ => pad.push((line, rows)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The marked lines with their kind, and the empty rows.
    type Marks = (
        Vec<(std::ops::Range<usize>, &'static str)>,
        Vec<(usize, usize)>,
    );

    fn marks(d: &Diff) -> Marks {
        let kind = |c: Color32| match c {
            REMOVED => "removed",
            ADDED => "added",
            _ => "changed",
        };
        let lines = d.lines.iter().map(|(r, c)| (r.clone(), kind(*c))).collect();
        (lines, d.pad.clone())
    }

    #[test]
    fn diff_marks_lines_and_lines_the_rest_up() {
        let a = Rope::from_str("one\ntwo\nthree\nfour\nfive\n");
        let b = Rope::from_str("zero\none\nTWO\nthree\nfive\nsix\nseven\n");
        let ([left, right], n) = diff(&a, &b);
        assert_eq!(n, 4);
        // "zero" added at the top: an empty row above "one" on the left. "two" changed.
        // "four" removed: an empty row on the right. "six" and "seven" added at the end.
        assert_eq!(
            marks(&left),
            (
                vec![(1..2, "changed"), (3..4, "removed")],
                vec![(0, 1), (5, 2)],
            )
        );
        assert_eq!(
            marks(&right),
            (
                vec![(0..1, "added"), (2..3, "changed"), (5..7, "added")],
                vec![(4, 1)],
            )
        );
        // Both sides take as many rows: their lines plus their empty rows.
        let rows = |r: &Rope, d: &Diff| r.len_lines() + d.pad.iter().map(|p| p.1).sum::<usize>();
        assert_eq!(rows(&a, &left), rows(&b, &right));

        let ([left, right], n) = diff(&a, &a.clone());
        assert_eq!((n, left.lines.len(), right.pad.len()), (0, 0, 0));
    }

    #[test]
    fn changes_are_what_differs_from_the_saved_text() {
        let base = Rope::from_str("one\ntwo\nthree\nfour\n");
        let now = Rope::from_str("one\nTWO\nnew\nthree\n");
        let c = changes(&base, &now);
        let kinds: Vec<_> = (c.lines.iter())
            .map(|(r, color)| (r.clone(), *color == editor::ADDED))
            .collect();
        // "two" changed (and "new" with it, one block), "four" deleted before the last line.
        assert_eq!(kinds, vec![(1..3, false)]);
        assert_eq!(c.deleted, vec![4]);
        let c = changes(&base, &Rope::from_str("zero\none\ntwo\nthree\nfour\n"));
        assert_eq!((c.lines, c.deleted), (vec![(0..1, editor::ADDED)], vec![]));
    }

    #[test]
    fn a_changed_block_pads_the_shorter_side() {
        let a = Rope::from_str("same\nx\nend");
        let b = Rope::from_str("same\ny1\ny2\ny3\nend");
        let ([left, right], n) = diff(&a, &b);
        assert_eq!(n, 1);
        assert_eq!(marks(&left), (vec![(1..2, "changed")], vec![(2, 2)]));
        assert_eq!(marks(&right), (vec![(1..4, "changed")], vec![]));
    }
}
