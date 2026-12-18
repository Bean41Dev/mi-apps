//! Find and replace. The search for all matches runs on a worker thread over a snapshot of the
//! text and is restarted (the old one cancelled) whenever the text or the query changes.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use eframe::egui;
use regex::{Regex, RegexBuilder};
use ropey::Rope;

use crate::doc::{Doc, EditKind, Selection};

#[derive(Clone, PartialEq, Default)]
pub struct Query {
    pub text: String,
    pub case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

impl Query {
    fn pattern(&self) -> String {
        let pattern = if self.regex {
            self.text.clone()
        } else {
            regex::escape(&self.text)
        };
        if self.whole_word {
            format!(r"\b(?:{pattern})\b")
        } else {
            pattern
        }
    }

    pub fn build(&self) -> Result<Regex, regex::Error> {
        RegexBuilder::new(&self.pattern())
            .case_insensitive(!self.case)
            .multi_line(true)
            .build()
    }

    /// The same search over raw bytes, for files on disk that may not be UTF-8.
    pub fn build_bytes(&self) -> Result<regex::bytes::Regex, regex::Error> {
        regex::bytes::RegexBuilder::new(&self.pattern())
            .case_insensitive(!self.case)
            .multi_line(true)
            .build()
    }
}

/// All non-empty matches in `text`, as char ranges. Stops early (returning what it has)
/// when `cancel` is set.
pub fn find_all(re: &Regex, text: &str, cancel: &AtomicBool) -> Vec<Range<usize>> {
    let (mut byte, mut char) = (0, 0);
    let mut out = Vec::new();
    for m in re.find_iter(text).filter(|m| !m.is_empty()) {
        if out.len() % 1024 == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        char += text[byte..m.start()].chars().count();
        let len = m.as_str().chars().count();
        out.push(char..char + len);
        (byte, char) = (m.end(), char + len);
    }
    out
}

/// What the current matches were computed for.
#[derive(Clone, PartialEq)]
struct Key {
    tab: u64,
    version: u64,
    query: Query,
}

struct Running {
    key: Key,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Vec<Range<usize>>>,
}

#[derive(Default)]
pub struct FindBar {
    pub open: bool,
    pub replace: bool,
    pub query: Query,
    pub replacement: String,
    /// Focus the query field on the next frame.
    focus: bool,
    error: Option<String>,
    /// Result of the last finished replace all.
    replaced: Option<usize>,
    /// What the last copy button copied ("12 matches"), until the query changes.
    copied: Option<String>,
    done: Option<Key>,
    matches: Arc<Vec<Range<usize>>>,
    running: Option<Running>,
}

/// What the bar asks the app to do.
pub enum Action {
    None,
    Next,
    Previous,
    Replace,
    ReplaceAll,
    Close,
}

impl FindBar {
    /// Opens the bar (with the selection as the query when it's a single line).
    pub fn open(&mut self, doc: &Doc, replace: bool) {
        self.open = true;
        self.replace = replace;
        self.focus = true;
        let selected = doc.selected_text();
        if !selected.is_empty() && !selected.contains('\n') {
            self.query.text = selected;
        }
    }

    /// The matches for this document, if the search is open and has finished for its current
    /// text. Starts or restarts the search when needed.
    pub fn matches(&mut self, ctx: &egui::Context, tab: u64, doc: &Doc) -> &[Range<usize>] {
        if !self.open || self.query.text.is_empty() {
            self.running = None;
            self.done = None;
            self.error = None;
            return &[];
        }
        let key = Key {
            tab,
            version: doc.version,
            query: self.query.clone(),
        };
        if let Some(run) = &self.running
            && let Ok(found) = run.rx.try_recv()
        {
            self.matches = Arc::new(found);
            self.done = Some(run.key.clone());
            self.running = None;
        }
        let wanted = self.done.as_ref() != Some(&key);
        if wanted && self.running.as_ref().is_none_or(|r| r.key != key) {
            self.start(ctx, key.clone(), doc.rope.clone());
        }
        // While a new search runs, stale matches of the same tab stay up rather than flicker.
        match &self.done {
            Some(done) if done.tab == tab && done.query == self.query => &self.matches,
            _ => &[],
        }
    }

    /// Whether the matches belong to this document's current text and the current query.
    pub fn up_to_date(&self, tab: u64, doc: &Doc) -> bool {
        self.done
            .as_ref()
            .is_some_and(|k| k.tab == tab && k.version == doc.version && k.query == self.query)
    }

    fn start(&mut self, ctx: &egui::Context, key: Key, rope: Rope) {
        if let Some(old) = self.running.take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        let re = match key.query.build() {
            Ok(re) => re,
            Err(e) => {
                self.error = Some(short_error(&e));
                self.done = Some(key);
                self.matches = Arc::default();
                return;
            }
        };
        self.error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let stop = Arc::clone(&cancel);
        thread::spawn(move || {
            let text = rope.to_string();
            let found = find_all(&re, &text, &stop);
            if !stop.load(Ordering::Relaxed) && tx.send(found).is_ok() {
                ctx.request_repaint();
            }
        });
        self.running = Some(Running { key, cancel, rx });
    }

    /// Draws the bar; returns what the user asked for.
    pub fn ui(&mut self, ui: &mut egui::Ui, doc: &Doc, matches: &[Range<usize>]) -> Action {
        let mut action = Action::None;
        let searching = self.running.is_some();
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.query.text)
                    .hint_text("Find")
                    .desired_width(260.0),
            );
            if std::mem::take(&mut self.focus) {
                field.request_focus();
                select_all_text(ui, field.id, &self.query.text);
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                action = if ui.input(|i| i.modifiers.shift) {
                    Action::Previous
                } else {
                    Action::Next
                };
                field.request_focus();
            }
            if field.changed() {
                self.replaced = None;
                self.copied = None;
            }
            toggle(ui, &mut self.query.case, "Aa", "Match case");
            toggle(ui, &mut self.query.whole_word, "W", "Whole word");
            toggle(ui, &mut self.query.regex, ".*", "Regular expression");
            if ui
                .button("⏶")
                .on_hover_text("Previous (Shift+F3)")
                .clicked()
            {
                action = Action::Previous;
            }
            if ui.button("⏷").on_hover_text("Next (F3)").clicked() {
                action = Action::Next;
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if !self.query.text.is_empty() && !(searching && matches.is_empty()) {
                ui.label(match (current(matches, doc.sel), matches.len()) {
                    (_, 0) => "No results".to_owned(),
                    (Some(i), n) => format!("{} of {n}", i + 1),
                    (None, n) => format!("{n} results"),
                });
            }
            if let Some(copied) = &self.copied {
                ui.weak(format!("Copied {copied}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Close (Esc)").clicked() {
                    action = Action::Close;
                }
                let label = if self.replace {
                    "Hide replace"
                } else {
                    "Replace…"
                };
                if ui.small_button(label).clicked() {
                    self.replace = !self.replace;
                }
                // Not while a new search runs: the matches shown meanwhile are the ones from
                // before the last edit, at old positions.
                let found = !matches.is_empty() && !searching;
                let lines = egui::Button::new("Copy lines").small();
                let hint = "Copy the lines with a match, each once";
                if ui.add_enabled(found, lines).on_hover_text(hint).clicked() {
                    let (text, n) = matched_lines(doc, matches);
                    ui.ctx().copy_text(text);
                    self.copied = Some(plural(n, "line"));
                }
                let texts = egui::Button::new("Copy matches").small();
                let hint = "Copy the matched text, one match per line";
                if ui.add_enabled(found, texts).on_hover_text(hint).clicked() {
                    ui.ctx().copy_text(matched_text(doc, matches));
                    self.copied = Some(plural(matches.len(), "match"));
                }
            });
        });
        if self.replace {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.replacement)
                        .hint_text(if self.query.regex {
                            "Replace ($1 for groups)"
                        } else {
                            "Replace"
                        })
                        .desired_width(260.0),
                );
                let enabled = doc.read_only.is_none() && !matches.is_empty();
                if ui
                    .add_enabled(enabled, egui::Button::new("Replace"))
                    .clicked()
                {
                    action = Action::Replace;
                }
                if ui
                    .add_enabled(enabled, egui::Button::new("Replace all"))
                    .clicked()
                {
                    action = Action::ReplaceAll;
                }
                if let Some(n) = self.replaced {
                    ui.label(format!("Replaced {n}"));
                }
            });
        }
        action
    }

    /// Replaces the selected match, if the selection is one, and selects the next match.
    /// Returns false when the selection wasn't a match (the caller then just moves to the next).
    pub fn replace_one(&mut self, doc: &mut Doc, matches: &[Range<usize>]) -> bool {
        let Some(i) = current(matches, doc.sel) else {
            return false;
        };
        let Ok(re) = self.query.build() else {
            return false;
        };
        let range = matches[i].clone();
        let text = doc.rope.to_string();
        let start = doc.rope.char_to_byte(range.start);
        let Some(caps) = re
            .captures_at(&text, start)
            .filter(|c| c.get(0).is_some_and(|m| m.start() == start))
        else {
            return false;
        };
        let with = self.expand(&caps);
        let end = range.start + with.chars().count();
        doc.edit(vec![(range, with)], EditKind::Other, Selection::cursor(end));
        true
    }

    pub fn replace_all(&mut self, doc: &mut Doc) {
        let Ok(re) = self.query.build() else { return };
        let text = doc.rope.to_string();
        let (mut byte, mut char) = (0, 0);
        let edits: Vec<_> = re
            .captures_iter(&text)
            .filter_map(|caps| {
                let m = caps.get(0).filter(|m| !m.is_empty())?;
                char += text[byte..m.start()].chars().count();
                let len = m.as_str().chars().count();
                let range = char..char + len;
                (byte, char) = (m.end(), char + len);
                Some((range, self.expand(&caps)))
            })
            .collect();
        self.replaced = Some(edits.len());
        let new_len = edits.iter().fold(doc.len_chars(), |len, (range, with)| {
            len + with.chars().count() - range.len()
        });
        let cursor = Selection::cursor(doc.sel.range().start.min(new_len));
        doc.edit(edits, EditKind::Other, cursor);
    }

    fn expand(&self, caps: &regex::Captures) -> String {
        if self.query.regex {
            let mut out = String::new();
            caps.expand(&self.replacement, &mut out);
            out
        } else {
            self.replacement.clone()
        }
    }
}

/// The match the selection is exactly on.
fn current(matches: &[Range<usize>], sel: Selection) -> Option<usize> {
    let range = sel.range();
    matches
        .binary_search_by_key(&range.start, |m| m.start)
        .ok()
        .filter(|&i| matches[i] == range)
}

/// The next match after the selection (or the previous one before it), wrapping around.
pub fn step(matches: &[Range<usize>], sel: Selection, forward: bool) -> Option<Range<usize>> {
    let range = sel.range();
    let i = if forward {
        // From a selection (e.g. the current match), only matches after its start.
        let from = range.start + usize::from(!sel.is_empty());
        let i = matches.partition_point(|m| m.start < from);
        if i == matches.len() { 0 } else { i }
    } else {
        let i = matches.partition_point(|m| m.start < range.start);
        if i == 0 {
            matches.len().checked_sub(1)?
        } else {
            i - 1
        }
    };
    matches.get(i).cloned()
}

fn plural(n: usize, what: &str) -> String {
    match (n, what) {
        (1, _) => format!("1 {what}"),
        (_, "match") => format!("{n} matches"),
        _ => format!("{n} {what}s"),
    }
}

/// The matched text, one match per line.
fn matched_text(doc: &Doc, matches: &[Range<usize>]) -> String {
    let texts: Vec<String> = matches.iter().map(|m| doc.slice(m.clone())).collect();
    texts.join("\n")
}

/// The lines with a match (all of them for a match over several lines), each once and in
/// order, without their line breaks; and how many.
fn matched_lines(doc: &Doc, matches: &[Range<usize>]) -> (String, usize) {
    let rope = &doc.rope;
    let mut lines: Vec<usize> = Vec::new();
    for m in matches {
        let first = rope.char_to_line(m.start);
        let last = rope.char_to_line(m.end.saturating_sub(1).max(m.start));
        // Matches come in order, so a line already taken is the last one taken.
        let from = lines.last().map_or(first, |&l| first.max(l + 1));
        lines.extend(from..=last);
    }
    let texts: Vec<String> = (lines.iter())
        .map(|&l| rope.line(l).to_string().trim_end_matches('\n').to_owned())
        .collect();
    (texts.join("\n"), lines.len())
}

fn toggle(ui: &mut egui::Ui, on: &mut bool, label: &str, hint: &str) {
    if ui
        .add(crate::toggle_button(ui, *on, label))
        .on_hover_text(hint)
        .clicked()
    {
        *on = !*on;
    }
}

fn select_all_text(ui: &egui::Ui, id: egui::Id, text: &str) {
    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
        let all = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        );
        state.cursor.set_char_range(Some(all));
        state.store(ui.ctx(), id);
    }
}

/// regex errors span several lines with a caret diagram; keep the last line.
fn short_error(e: &regex::Error) -> String {
    let text = e.to_string();
    text.lines()
        .last()
        .unwrap_or("Invalid pattern")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str, case: bool, whole_word: bool, regex: bool) -> Regex {
        Query {
            text: text.into(),
            case,
            whole_word,
            regex,
        }
        .build()
        .unwrap()
    }

    fn all(re: &Regex, text: &str) -> Vec<Range<usize>> {
        find_all(re, text, &AtomicBool::new(false))
    }

    #[test]
    fn options_shape_the_pattern() {
        let text = "Cat cat category a.c";
        assert_eq!(all(&query("cat", false, false, false), text).len(), 3);
        assert_eq!(all(&query("cat", true, false, false), text), [4..7, 8..11]);
        assert_eq!(all(&query("cat", false, true, false), text), [0..3, 4..7]);
        assert_eq!(
            all(&query("a.c", false, false, false), text),
            vec![17..20],
            "literal dot"
        );
        assert_eq!(all(&query("a.c", false, false, true), text).len(), 1);
        assert!(
            Query {
                text: "(".into(),
                regex: true,
                ..Query::default()
            }
            .build()
            .is_err()
        );
    }

    #[test]
    fn copies_the_matches_or_the_lines_with_one() {
        let mut doc = Doc::new(None);
        doc.rope = Rope::from_str("a=1, b=2\nnone\nc=3\nd=\n4");
        // Two on the first line, one on the third, one over the last two lines.
        let matches = all(
            &query(r"\w=\s*\d", false, false, true),
            &doc.rope.to_string(),
        );
        assert_eq!(matches.len(), 4);
        assert_eq!(matched_text(&doc, &matches), "a=1\nb=2\nc=3\nd=\n4");
        let (lines, n) = matched_lines(&doc, &matches);
        assert_eq!(
            lines, "a=1, b=2\nc=3\nd=\n4",
            "each line once, \"none\" left out"
        );
        assert_eq!(n, 4);
        assert_eq!(plural(1, "match"), "1 match");
        assert_eq!(plural(3, "line"), "3 lines");
    }

    #[test]
    fn matches_are_char_ranges_and_never_empty() {
        let text = "été é\nx";
        assert_eq!(
            all(&query("é", true, false, false), text),
            [0..1, 2..3, 4..5]
        );
        assert!(all(&query("^", false, false, true), text).is_empty());
        assert_eq!(
            all(&query("^x", false, false, true), text),
            vec![6..7],
            "multi-line anchors"
        );
    }

    #[test]
    fn stepping_wraps_and_skips_the_current_match() {
        let m = [2..4, 6..8, 10..12];
        let at = |a, h| Selection { anchor: a, head: h };
        assert_eq!(step(&m, at(0, 0), true), Some(2..4));
        assert_eq!(
            step(&m, at(2, 2), true),
            Some(2..4),
            "a match starting at the cursor"
        );
        assert_eq!(
            step(&m, at(2, 4), true),
            Some(6..8),
            "from a selected match"
        );
        assert_eq!(step(&m, at(10, 12), true), Some(2..4), "wraps");
        assert_eq!(step(&m, at(6, 8), false), Some(2..4));
        assert_eq!(step(&m, at(2, 4), false), Some(10..12), "wraps back");
        assert_eq!(step(&[], at(0, 0), true), None);
    }

    #[test]
    fn replace_expands_groups_and_is_one_undo_step() {
        let mut doc = Doc::new(None);
        doc.rope = Rope::from_str("a=1, bé=22");
        let mut bar = FindBar {
            query: Query {
                text: r"(\w+)=(\d+)".into(),
                regex: true,
                ..Query::default()
            },
            replacement: "$2:$1".into(),
            ..FindBar::default()
        };
        bar.replace_all(&mut doc);
        assert_eq!(doc.rope, "1:a, 22:bé");
        assert_eq!(bar.replaced, Some(2));
        doc.undo();
        assert_eq!(doc.rope, "a=1, bé=22");

        let matches = [0..3, 5..10];
        doc.sel = Selection {
            anchor: 5,
            head: 10,
        };
        assert!(bar.replace_one(&mut doc, &matches));
        assert_eq!(doc.rope, "a=1, 22:bé");
        doc.sel = Selection::cursor(0);
        assert!(
            !bar.replace_one(&mut doc, &matches),
            "the selection isn't a match"
        );
    }
}
