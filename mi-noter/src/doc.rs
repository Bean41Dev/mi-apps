//! One open document: the text (a rope), where it lives on disk, how it's encoded, the
//! selection, and undo/redo.

use std::ops::Range;
use std::path::PathBuf;

use ropey::Rope;

use crate::files::Stamp;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    pub bom: bool,
    /// Why the document can't be edited, e.g. the file isn't valid UTF-8.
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

struct Group {
    id: u64,
    kind: EditKind,
    edits: Vec<Edit>,
    before: Selection,
    after: Selection,
}

pub struct Doc {
    pub rope: Rope,
    pub path: Option<PathBuf>,
    pub eol: LineEnding,
    pub mixed_eol: bool,
    pub bom: bool,
    pub read_only: Option<String>,
    pub sel: Selection,
    /// Bumped on every change to the text; caches compare against it.
    pub version: u64,
    undo: Vec<Group>,
    redo: Vec<Group>,
    /// The top undo group when the file was last saved (None: nothing to undo).
    saved: Option<u64>,
    next_group: u64,
    /// Since `take_changed` was last called: the first char that changed, and how many chars
    /// at the end are unchanged.
    changed: Option<(usize, usize)>,
    /// The file on disk as last read or saved; a different stamp means another program
    /// changed it.
    pub disk: Option<Stamp>,
}

impl Doc {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            rope: Rope::new(),
            path,
            eol: LineEnding::Lf,
            mixed_eol: false,
            bom: false,
            read_only: None,
            sel: Selection::default(),
            version: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            saved: None,
            next_group: 1,
            changed: None,
            disk: None,
        }
    }

    pub fn from_loaded(loaded: Loaded) -> Self {
        Self {
            rope: Rope::from_str(&loaded.text),
            eol: loaded.eol,
            mixed_eol: loaded.mixed_eol,
            bom: loaded.bom,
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
        self.bom = loaded.bom;
        self.read_only = loaded.read_only;
        self.disk = loaded.stamp;
        self.mark_saved(self.state());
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

    pub fn mark_saved(&mut self, state: Option<u64>) {
        self.saved = state;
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

    pub fn replace_selection(&mut self, text: &str, kind: EditKind) {
        self.replace(self.sel.range(), text, kind);
    }

    /// Applies several replacements as one undo step. `edits` are sorted by position and
    /// don't overlap; ranges refer to the text before any of them. `after` is the selection
    /// to leave behind.
    pub fn edit(
        &mut self,
        mut edits: Vec<(Range<usize>, String)>,
        kind: EditKind,
        after: Selection,
    ) {
        edits.retain(|(range, text)| !range.is_empty() || !text.is_empty());
        if edits.is_empty() {
            return;
        }
        let before = self.sel;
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
        self.sel = after;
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
        self.sel = group.before;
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
        self.sel = group.after;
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

    /// Where the text changed since the last call, for caches of what's around it: the first
    /// changed char, and how many chars at the end are unchanged.
    pub fn take_changed(&mut self) -> Option<(usize, usize)> {
        self.changed.take()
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
            d.replace_selection(&c.to_string(), EditKind::Typing);
        }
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
        d.mark_saved(d.state());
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
