//! One open document: the text (a rope), where it lives on disk, how it's encoded, the
//! selection, and undo/redo.

use std::ops::Range;
use std::path::PathBuf;

use ropey::Rope;

use crate::files::Stamp;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
        }
    }

    /// Where it's used.
    pub fn systems(self) -> &'static str {
        match self {
            Self::Lf => "Linux, macOS",
            Self::Crlf => "Windows",
        }
    }

    /// From now on, saving writes `self` at the end of every line. Unsaved until then.
    pub fn apply(self, doc: &mut Doc) {
        if doc.eol != self || doc.mixed_eol {
            doc.eol = self;
            doc.mixed_eol = false;
            doc.mark_unsaved();
        }
    }
}

/// How the text is stored in the file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Encoding {
    Utf8,
    /// UTF-8 starting with a byte order mark.
    Utf8Bom,
    /// UTF-16 little-endian, with a byte order mark (written, and needed to be recognised).
    Utf16Le,
    Utf16Be,
    /// The Latin-1 superset Windows calls ANSI (and Notepad++ too).
    Windows1252,
}

impl Encoding {
    pub const ALL: [Self; 5] = [
        Self::Utf8,
        Self::Utf8Bom,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Windows1252,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Windows1252 => "Windows-1252",
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            Self::Windows1252 => "Windows-1252 (Latin-1)",
            other => other.label(),
        }
    }

    /// From now on, saving writes the text in `self`. Unsaved until then.
    pub fn apply(self, doc: &mut Doc) {
        if doc.encoding != self {
            doc.encoding = self;
            doc.mark_unsaved();
        }
    }
}

/// A selection in char indices; `head` is where the cursor is, `anchor` where the selection
/// started. Empty when they're equal.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn cursor(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// What an edit was, for grouping undo steps: a run of typing or of deleting undoes in one
/// step, everything else on its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
    Typing,
    Deleting,
    Other,
}

/// The file the text was loaded from, decoded. See `files::decode`.
pub struct Loaded {
    pub path: PathBuf,
    /// With '\n' line endings only.
    pub text: String,
    pub eol: LineEnding,
    /// The file had both CRLF and LF endings; saving writes `eol` everywhere.
    pub mixed_eol: bool,
    pub encoding: Encoding,
    /// Why the document can't be edited, e.g. the file is binary.
    pub read_only: Option<String>,
    /// Widest line in columns (tabs expanded), for the horizontal scroll range.
    pub max_cols: usize,
    /// The file as it was read.
    pub stamp: Option<Stamp>,
}

struct Edit {
    at: usize,
    removed: String,
    inserted: String,
}

/// The main selection and the extra carets.
type Carets = (Selection, Vec<Selection>);

struct Group {
    id: u64,
    kind: EditKind,
    edits: Vec<Edit>,
    before: Carets,
    after: Carets,
}

pub struct Doc {
    pub rope: Rope,
    pub path: Option<PathBuf>,
    pub eol: LineEnding,
    pub mixed_eol: bool,
    pub encoding: Encoding,
    pub read_only: Option<String>,
    /// The main selection: the one the view follows, find and the status bar use.
    pub sel: Selection,
    /// Extra carets (Ctrl+click), in text order, apart from each other and from `sel`; see
    /// `set_carets`. An edit through `edit` (one selection after it) drops them.
    pub others: Vec<Selection>,
    /// Bumped on every change to the text; caches compare against it.
    pub version: u64,
    undo: Vec<Group>,
    redo: Vec<Group>,
    /// The top undo group when the file was last saved (None: nothing to undo).
    saved: Option<u64>,
    next_group: u64,
    /// Since version `changed_from`: the first char that changed, and how many chars at the
    /// end are unchanged.
    changed: Option<(usize, usize)>,
    changed_from: u64,
    /// The file on disk as last read or saved; a different stamp means another program
    /// changed it.
    pub disk: Option<Stamp>,
    /// The text as last read or saved: what the change bars compare with.
    pub saved_text: Rope,
}

impl Doc {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            rope: Rope::new(),
            path,
            eol: LineEnding::Lf,
            mixed_eol: false,
            encoding: Encoding::Utf8,
            read_only: None,
            sel: Selection::default(),
            others: Vec::new(),
            version: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            saved: None,
            next_group: 1,
            changed: None,
            changed_from: 0,
            disk: None,
            saved_text: Rope::new(),
        }
    }

    pub fn from_loaded(loaded: Loaded) -> Self {
        let rope = Rope::from_str(&loaded.text);
        Self {
            saved_text: rope.clone(),
            rope,
            eol: loaded.eol,
            mixed_eol: loaded.mixed_eol,
            encoding: loaded.encoding,
            read_only: loaded.read_only,
            disk: loaded.stamp,
            ..Self::new(Some(loaded.path))
        }
    }

    /// Takes the file's text as it is on disk now. One undo step, so Ctrl+Z gets the previous
    /// text back (and then counts as unsaved). Only the part that differs is replaced: a
    /// growing log adds just its new lines (and keeps its undo step small), and the cursor
    /// stays on the same text.
    pub fn reload(&mut self, loaded: Loaded) {
        if let Some((range, insert)) = changed_part(&self.rope, &loaded.text) {
            let (removed, inserted) = (range.end - range.start, insert.chars().count());
            let head = match self.sel.head {
                head if head > range.end => head - removed + inserted,
                head => head.min(range.start + inserted),
            };
            self.edit(
                vec![(range, insert)],
                EditKind::Other,
                Selection::cursor(head),
            );
        }
        self.eol = loaded.eol;
        self.mixed_eol = loaded.mixed_eol;
        self.encoding = loaded.encoding;
        self.read_only = loaded.read_only;
        self.disk = loaded.stamp;
        self.mark_saved(self.state(), self.rope.clone());
    }

    /// Unsaved until the next save, whatever undo does: e.g. its file was deleted.
    pub fn mark_unsaved(&mut self) {
        // Groups are numbered from 1 up, so this one never comes.
        self.saved = Some(u64::MAX);
    }

    pub fn is_dirty(&self) -> bool {
        self.state() != self.saved
    }

    /// Identifies the text as it is now, to mark it saved once a save started now succeeds.
    pub fn state(&self) -> Option<u64> {
        self.undo.last().map(|g| g.id)
    }

    /// `text`: the text saved, which edits made while saving don't change.
    pub fn mark_saved(&mut self, state: Option<u64>, text: Rope) {
        self.saved = state;
        self.saved_text = text;
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn slice(&self, range: Range<usize>) -> String {
        self.rope.slice(range).to_string()
    }

    pub fn selected_text(&self) -> String {
        self.slice(self.sel.range())
    }

    /// Replaces `range` with `text` and puts the cursor after it, as one undo step (merged
    /// with the previous one while typing or deleting continues in place).
    pub fn replace(&mut self, range: Range<usize>, text: &str, kind: EditKind) {
        let end = range.start + text.chars().count();
        self.edit(vec![(range, text.to_owned())], kind, Selection::cursor(end));
    }

    /// One selection, without extra carets.
    pub fn select(&mut self, sel: Selection) {
        self.sel = sel;
        self.others.clear();
    }

    /// Sets the main selection and the extra carets, in text order; ones that overlap or meet
    /// merge (into the main one if it's among them).
    pub fn set_carets(&mut self, main: Selection, others: Vec<Selection>) {
        let mut all: Vec<(Selection, bool)> = others.into_iter().map(|s| (s, false)).collect();
        all.push((main, true));
        all.sort_by_key(|(s, _)| (s.range().start, s.range().end));
        let mut merged: Vec<(Selection, bool)> = Vec::with_capacity(all.len());
        for (s, is_main) in all {
            if let Some((last, last_main)) = merged.last_mut() {
                let (a, b) = (last.range(), s.range());
                let meet = b.start < a.end
                    || b.start == a.start
                    || (b.start == a.end && (a.is_empty() || b.is_empty()));
                if meet {
                    let (start, end) = (a.start, a.end.max(b.end));
                    // Keeps the direction of the main one, else of the first.
                    let forward = if is_main {
                        s.anchor <= s.head
                    } else {
                        last.anchor <= last.head
                    };
                    *last = match forward {
                        true => Selection {
                            anchor: start,
                            head: end,
                        },
                        false => Selection {
                            anchor: end,
                            head: start,
                        },
                    };
                    *last_main |= is_main;
                    continue;
                }
            }
            merged.push((s, is_main));
        }
        let main = merged
            .iter()
            .position(|(_, m)| *m)
            .expect("the main one is kept");
        self.sel = merged[main].0;
        self.others = merged
            .into_iter()
            .filter(|(_, m)| !m)
            .map(|(s, _)| s)
            .collect();
    }

    /// Applies several replacements as one undo step. `edits` are sorted by position and
    /// don't overlap; ranges refer to the text before any of them. `after` is the selection
    /// to leave behind (no extra carets).
    pub fn edit(&mut self, edits: Vec<(Range<usize>, String)>, kind: EditKind, after: Selection) {
        self.edit_carets(edits, kind, after, Vec::new());
    }

    /// `edit`, leaving `after` and the extra carets `others` behind.
    // shortcut: typing at several carets is one undo step per keystroke (only single edits
    // merge into a run); group them like single-caret typing if that gets in the way.
    pub fn edit_carets(
        &mut self,
        mut edits: Vec<(Range<usize>, String)>,
        kind: EditKind,
        after: Selection,
        others: Vec<Selection>,
    ) {
        edits.retain(|(range, text)| !range.is_empty() || !text.is_empty());
        if edits.is_empty() {
            return;
        }
        let before = (self.sel, std::mem::take(&mut self.others));
        // Last first, so earlier positions stay valid.
        let mut applied: Vec<Edit> = edits
            .into_iter()
            .rev()
            .map(|(range, inserted)| {
                let removed = self.slice(range.clone());
                self.rope.remove(range.clone());
                self.rope.insert(range.start, &inserted);
                self.changed(range.start, range.start + inserted.chars().count());
                Edit {
                    at: range.start,
                    removed,
                    inserted,
                }
            })
            .collect();
        self.set_carets(after, others);
        let after = (self.sel, self.others.clone());
        self.redo.clear();

        if let Some(top) = self.undo.last_mut()
            && applied.len() == 1
            && Some(top.id) != self.saved
            && continues(top, kind, &applied[0])
        {
            top.edits.append(&mut applied);
            top.after = after;
            return;
        }
        let id = self.next_group;
        self.next_group += 1;
        self.undo.push(Group {
            id,
            kind,
            edits: applied,
            before,
            after,
        });
    }

    pub fn undo(&mut self) -> bool {
        let Some(group) = self.undo.pop() else {
            return false;
        };
        for e in group.edits.iter().rev() {
            self.rope.remove(e.at..e.at + e.inserted.chars().count());
            self.rope.insert(e.at, &e.removed);
            self.changed(e.at, e.at + e.removed.chars().count());
        }
        (self.sel, self.others) = group.before.clone();
        self.redo.push(group);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(group) = self.redo.pop() else {
            return false;
        };
        for e in &group.edits {
            self.rope.remove(e.at..e.at + e.removed.chars().count());
            self.rope.insert(e.at, &e.inserted);
            self.changed(e.at, e.at + e.inserted.chars().count());
        }
        (self.sel, self.others) = group.after.clone();
        self.undo.push(group);
        true
    }

    /// The text was just changed from `at` to `end` (the end of the new text). What's after
    /// it stays unchanged however later edits shift it, unless they change it too, which
    /// leaves less unchanged: so the smallest tail holds for all of them.
    fn changed(&mut self, at: usize, end: usize) {
        self.version += 1;
        let tail = self.rope.len_chars() - end;
        self.changed = Some(match self.changed {
            Some((from, t)) => (from.min(at), t.min(tail)),
            None => (at, tail),
        });
    }

    /// Where the text changed since version `seen`, for a cache of what's around it: the
    /// first changed char, and how many chars at the end are unchanged. None when it hasn't.
    /// The changes are tracked for one cache at a time: one that missed some, because another
    /// cache of the same text (a compare pane) took them, gets the whole text as changed.
    pub fn changes_since(&mut self, seen: u64) -> Option<(usize, usize)> {
        if seen == self.version {
            return None;
        }
        let changed = self.changed.take();
        let from = std::mem::replace(&mut self.changed_from, self.version);
        match from == seen {
            true => changed,
            false => Some((0, 0)),
        }
    }

    /// Ends the current run of typing, so the next edit is a separate undo step.
    pub fn break_undo_group(&mut self) {
        if let Some(top) = self.undo.last_mut() {
            top.kind = EditKind::Other;
        }
    }

    /// A fresh, never-edited "Untitled" document: opening a file may replace it.
    pub fn is_pristine(&self) -> bool {
        self.path.is_none() && self.undo.is_empty() && self.redo.is_empty() && self.len_chars() == 0
    }
}

/// Whether `next` continues the run of typing or deleting in `top`: same kind, at the same
/// place, and typing breaks at word starts so undo goes back a word at a time.
fn continues(top: &Group, kind: EditKind, next: &Edit) -> bool {
    let Some(last) = top.edits.last() else {
        return false;
    };
    match kind {
        EditKind::Typing if top.kind == EditKind::Typing => {
            let typed_at = last.at + last.inserted.chars().count();
            let starts_word = |s: &str| s.chars().next().is_some_and(|c| !c.is_whitespace());
            let ended_space = last
                .inserted
                .chars()
                .last()
                .is_some_and(char::is_whitespace);
            next.removed.is_empty()
                && next.at == typed_at
                && !next.inserted.contains('\n')
                && !(ended_space && starts_word(&next.inserted))
        }
        // Backspace runs move left, Delete runs stay put.
        EditKind::Deleting if top.kind == EditKind::Deleting => {
            next.inserted.is_empty()
                && (next.at + next.removed.chars().count() == last.at || next.at == last.at)
        }
        _ => false,
    }
}

/// The chars of `rope` that differ from `text` and what replaces them, or None when they're
/// the same: everything but the longest common start and end.
fn changed_part(rope: &Rope, text: &str) -> Option<(Range<usize>, String)> {
    let new = text.as_bytes();
    let (old_len, new_len) = (rope.len_bytes(), new.len());
    let mut start = rope.bytes().zip(new).take_while(|(a, b)| a == *b).count();
    if start == old_len && start == new_len {
        return None;
    }
    // Equal bytes before a char boundary in `text` end on one in the rope too.
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = 0;
    let mut old = rope.bytes_at(old_len);
    while end < (old_len - start).min(new_len - start) && old.prev() == Some(new[new_len - 1 - end])
    {
        end += 1;
    }
    while !text.is_char_boundary(new_len - end) {
        end -= 1;
    }
    let range = rope.byte_to_char(start)..rope.byte_to_char(old_len - end);
    Some((range, text[start..new_len - end].to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Doc {
        let mut d = Doc::new(None);
        d.rope = Rope::from_str(text);
        d
    }

    fn type_text(d: &mut Doc, text: &str) {
        for c in text.chars() {
            d.replace(d.sel.range(), &c.to_string(), EditKind::Typing);
        }
    }

    #[test]
    fn a_cache_that_missed_changes_gets_the_whole_text() {
        let mut d = doc("one\ntwo\n");
        // Two caches of the text (a tab and a compare pane), both up to date at version 0.
        let (mut tab, mut pane) = (0, 0);
        d.replace(4..7, "TWO", EditKind::Other);
        assert_eq!(
            d.changes_since(pane),
            Some((4, 1)),
            "where the pane's edit was"
        );
        pane = d.version;
        assert_eq!(d.changes_since(pane), None);
        assert_eq!(
            d.changes_since(tab),
            Some((0, 0)),
            "the pane took them: all of it"
        );
        tab = d.version;
        d.replace(0..0, "x", EditKind::Other);
        assert_eq!(
            d.changes_since(tab),
            Some((0, 8)),
            "the tab's own edit again"
        );
        assert_eq!(d.changes_since(pane), Some((0, 0)));
    }

    #[test]
    fn reloading_is_one_undo_step_that_counts_as_saved() {
        let mut d = doc("one\ntwo\n");
        type_text(&mut d, "x");
        d.sel = Selection::cursor(6);
        d.reload(crate::files::decode(
            "/x".into(),
            b"one\r\nnew\r\n".to_vec(),
        ));
        assert_eq!(d.rope, "one\nnew\n");
        assert_eq!(d.eol, LineEnding::Crlf);
        assert_eq!(d.sel, Selection::cursor(6), "the cursor stays");
        assert!(!d.is_dirty());
        assert!(d.undo());
        assert_eq!(d.rope, "xone\ntwo\n", "Ctrl+Z gets the edits back");
        assert!(d.is_dirty());

        let mut same = doc("a\n");
        same.reload(crate::files::decode("/x".into(), b"a\n".to_vec()));
        assert!(!same.undo(), "the same text: nothing to undo");
        assert!(!same.is_dirty());
    }

    #[test]
    fn reloading_replaces_only_what_differs() {
        let reload = |old: &str, new: &str, cursor: usize| {
            let mut d = doc(old);
            d.sel = Selection::cursor(cursor);
            d.reload(crate::files::decode("/x".into(), new.into()));
            assert_eq!(d.rope, new);
            let edit = &d.undo.last().unwrap().edits[0];
            let changed = (edit.removed.clone(), edit.inserted.clone());
            (changed, d.sel.head)
        };
        // A growing log: only the new line, however long the file.
        let log = "line\n".repeat(10_000);
        let ((removed, inserted), _) = reload(&log, &format!("{log}new\n"), 0);
        assert_eq!((removed.as_str(), inserted.as_str()), ("", "new\n"));
        // A change in the middle; the cursor after it stays on the same text ("é" is one char).
        let ((removed, inserted), head) = reload("aé1é\nend", "aé22é\nend", 5);
        assert_eq!((removed.as_str(), inserted.as_str()), ("1", "22"));
        assert_eq!(head, 6, "still just before \"end\"");
        // Multi-byte chars sharing their first bytes: the change covers whole chars.
        let ((removed, inserted), _) = reload("xé", "xè", 0);
        assert_eq!((removed.as_str(), inserted.as_str()), ("é", "è"));
        // A rotated log, shorter than before.
        let ((removed, inserted), head) = reload("old\nlines\n", "new\n", 10);
        assert_eq!((removed.as_str(), inserted.as_str()), ("old\nlines", "new"));
        assert_eq!(head, 4, "still at the end");
    }

    #[test]
    fn typing_undoes_a_word_at_a_time_and_redo_restores() {
        let mut d = doc("");
        type_text(&mut d, "hello world");
        assert_eq!(d.rope, "hello world");
        assert!(d.undo());
        assert_eq!(d.rope, "hello ", "the second word is one step");
        assert!(d.undo());
        assert_eq!(d.rope, "");
        assert!(!d.undo());
        assert!(d.redo() && d.redo());
        assert_eq!(d.rope, "hello world");
        assert_eq!(d.sel, Selection::cursor(11));
    }

    #[test]
    fn moving_away_or_a_newline_starts_a_new_step() {
        let mut d = doc("ab");
        d.sel = Selection::cursor(2);
        type_text(&mut d, "cd");
        d.sel = Selection::cursor(0);
        type_text(&mut d, "x");
        type_text(&mut d, "\n");
        assert_eq!(d.rope, "x\nabcd");
        d.undo();
        assert_eq!(d.rope, "xabcd");
        d.undo();
        assert_eq!(d.rope, "abcd");
        d.undo();
        assert_eq!(d.rope, "ab");
    }

    #[test]
    fn carets_that_overlap_or_meet_merge() {
        let mut d = Doc::new(None);
        d.rope = Rope::from_str("0123456789");
        let others = vec![
            Selection { anchor: 2, head: 5 },
            Selection::cursor(8),
            Selection::cursor(8),
            Selection { anchor: 9, head: 7 },
        ];
        d.set_carets(Selection::cursor(5), others);
        assert_eq!(
            d.sel,
            Selection { anchor: 2, head: 5 },
            "the caret at the selection's end merged into it, which is now the main one"
        );
        assert_eq!(
            d.others,
            [Selection { anchor: 9, head: 7 }],
            "carets inside a selection merge into it, keeping its direction"
        );
        d.select(Selection::cursor(1));
        assert!(d.others.is_empty());
    }

    #[test]
    fn backspace_run_is_one_step() {
        let mut d = doc("abcd");
        for at in (1..4).rev() {
            d.replace(at..at + 1, "", EditKind::Deleting);
        }
        assert_eq!(d.rope, "a");
        d.undo();
        assert_eq!(d.rope, "abcd");
    }

    #[test]
    fn multi_edit_group_undoes_in_one_step() {
        let mut d = doc("a1 b1 c1");
        let edits = vec![(1..2, "22".into()), (4..5, "".into()), (7..8, "333".into())];
        d.edit(edits, EditKind::Other, Selection::cursor(0));
        assert_eq!(d.rope, "a22 b c333");
        d.undo();
        assert_eq!(d.rope, "a1 b1 c1");
        d.redo();
        assert_eq!(d.rope, "a22 b c333");
    }

    #[test]
    fn dirty_follows_the_saved_state_through_undo_and_redo() {
        let mut d = doc("");
        assert!(!d.is_dirty());
        type_text(&mut d, "ab");
        assert!(d.is_dirty());
        d.mark_saved(d.state(), d.rope.clone());
        assert!(!d.is_dirty());
        type_text(&mut d, "c");
        assert!(
            d.is_dirty(),
            "typing after a save isn't merged into the saved step"
        );
        d.undo();
        assert!(!d.is_dirty());
        d.undo();
        assert!(d.is_dirty());
        d.redo();
        assert!(!d.is_dirty());
        // A new edit after undo drops the redo branch, so the saved state is gone for good.
        d.undo();
        type_text(&mut d, "z");
        assert!(d.is_dirty());
    }
}
