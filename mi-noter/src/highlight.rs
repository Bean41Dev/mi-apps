//! Syntax highlighting with syntect's Sublime Text grammars, for the lines on screen only.
//!
//! The parser's state at a line depends on every line above it, so a worker thread parses a
//! snapshot of the text from the top and saves the state every `STEP` lines (a checkpoint),
//! but only as far as the view needs. Drawing a line starts from the nearest checkpoint above
//! it, and the colours of drawn lines are cached. An edit drops the checkpoints and cached
//! lines from the changed line down.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, LazyLock};
use std::thread;

use eframe::egui::{self, Color32};
use ropey::Rope;
use syntect::highlighting::{
    FontStyle, HighlightIterator, HighlightState, Highlighter, Theme, ThemeSet,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// Lines between checkpoints: at most this many lines are parsed before the first one drawn.
const STEP: usize = 32;
/// How far past the last line on screen the worker parses.
const LOOKAHEAD: usize = 2000;
/// Longer lines aren't parsed (grammars get very slow on them): they're drawn plain and the
/// state carries over them unchanged.
const MAX_LINE: usize = 10_000;
/// Cached line colours kept before the ones far from the view are dropped.
const MAX_CACHED: usize = 20_000;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);

fn syntaxes() -> &'static SyntaxSet {
    &SYNTAXES
}

fn theme(dark: bool) -> &'static Theme {
    &THEMES.themes[if dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    }]
}

/// A coloured piece of a line, as a byte range of the line without its '\n'.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub range: Range<usize>,
    pub color: Color32,
    pub italic: bool,
    pub underline: bool,
}

/// The parser state at the start of a line.
type Checkpoint = (ParseState, ScopeStack);

enum Msg {
    Checkpoints(Vec<Checkpoint>),
    /// The grammar failed on this text; stop highlighting it.
    Failed,
}

struct Worker {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

pub struct Highlight {
    /// None: no grammar for this file, drawn plain.
    syntax: Option<&'static SyntaxReference>,
    /// The file the grammar was picked for.
    path: Option<PathBuf>,
    /// `checkpoints[k]` is the state at the start of line `k * STEP`.
    checkpoints: Vec<Checkpoint>,
    lines: HashMap<usize, Vec<Span>>,
    /// The state after the last coloured run of lines, so scrolling on from there doesn't
    /// parse from the checkpoint again.
    resume: Option<(usize, Checkpoint)>,
    /// The theme the cached lines are coloured for.
    dark: bool,
    worker: Option<Worker>,
}

/// No grammar: plain text.
impl Default for Highlight {
    fn default() -> Self {
        Self {
            syntax: None,
            path: None,
            checkpoints: Vec::new(),
            lines: HashMap::new(),
            resume: None,
            dark: true,
            worker: None,
        }
    }
}

impl Highlight {
    /// Picks the grammar by file extension, then by file name (Makefile, Dockerfile…), then by
    /// the first line (`#!/bin/sh`, `<?xml`…).
    pub fn for_file(path: Option<&Path>, rope: &Rope) -> Self {
        let set = syntaxes();
        let by_name = |name: Option<&std::ffi::OsStr>| {
            name.and_then(|n| n.to_str())
                .and_then(|n| set.find_syntax_by_extension(n))
        };
        let syntax = path
            .and_then(|p| by_name(p.extension()).or_else(|| by_name(p.file_name())))
            .or_else(|| {
                let first: String = rope.line(0).chars().take(200).collect();
                set.find_syntax_by_first_line(&first)
            })
            .filter(|s| s.name != "Plain Text");
        Self {
            syntax,
            path: path.map(Path::to_path_buf),
            checkpoints: syntax
                .map(|s| (ParseState::new(s), ScopeStack::new()))
                .into_iter()
                .collect(),
            ..Self::default()
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The grammar's name, e.g. "Rust"; None for plain text.
    pub fn name(&self) -> Option<&str> {
        self.syntax.map(|s| s.name.as_str())
    }

    /// The text changed from `line` down.
    pub fn invalidate_from(&mut self, line: usize) {
        if let Some(worker) = self.worker.take() {
            worker.cancel.store(true, Ordering::Relaxed);
        }
        // The checkpoint at a block's start only depends on the lines above it.
        self.checkpoints
            .truncate((line / STEP + 1).min(self.checkpoints.len()));
        self.lines.retain(|&l, _| l < line);
        if self.resume.as_ref().is_some_and(|(at, _)| *at > line) {
            self.resume = None;
        }
    }

    /// The colours of `line`, if it has been highlighted.
    pub fn spans(&self, line: usize) -> Option<&[Span]> {
        self.lines.get(&line).map(Vec::as_slice)
    }

    /// Colours the lines in `visible` that can be, and keeps the worker parsing ahead of them.
    pub fn prepare(&mut self, ctx: &egui::Context, rope: &Rope, visible: Range<usize>, dark: bool) {
        if self.syntax.is_none() {
            return;
        }
        if dark != self.dark {
            self.dark = dark;
            self.lines.clear();
        }
        if let Some(worker) = &self.worker {
            loop {
                match worker.rx.try_recv() {
                    Ok(Msg::Checkpoints(batch)) => self.checkpoints.extend(batch),
                    Ok(Msg::Failed) => {
                        self.stop();
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.worker = None;
                        break;
                    }
                }
            }
        }
        let wanted = (visible.end + LOOKAHEAD).min(rope.len_lines());
        if self.worker.is_none() && self.checkpoints.len() * STEP < wanted {
            self.start_worker(ctx, rope, wanted);
        }
        if self.lines.len() > MAX_CACHED {
            let keep = visible.start.saturating_sub(STEP)..visible.end + STEP;
            self.lines.retain(|l, _| keep.contains(l));
        }

        // Colour each run of visible lines not cached yet. Lines past the last checkpoint wait
        // for the worker (drawn plain meanwhile).
        let end = visible.end.min(self.checkpoints.len() * STEP);
        let mut line = visible.start;
        while line < end {
            if self.lines.contains_key(&line) {
                line += 1;
                continue;
            }
            let run_end = (line..end)
                .find(|l| self.lines.contains_key(l))
                .unwrap_or(end);
            if self.colour_run(rope, line..run_end, dark).is_err() {
                return self.stop();
            }
            line = run_end;
        }
    }

    fn colour_run(&mut self, rope: &Rope, run: Range<usize>, dark: bool) -> Result<(), ()> {
        let block = run.start / STEP * STEP;
        let (from, (mut parse, mut stack)) = match &self.resume {
            Some((at, state)) if (block..=run.start).contains(at) => (*at, state.clone()),
            _ => (block, self.checkpoints[run.start / STEP].clone()),
        };
        let set = syntaxes();
        for line in from..run.start {
            advance(&mut parse, &mut stack, &line_with_break(rope, line), set)?;
        }
        let highlighter = Highlighter::new(theme(dark));
        let mut state = HighlightState::new(&highlighter, stack);
        for line in run.clone() {
            let text = line_with_break(rope, line);
            let spans = if text.len() > MAX_LINE {
                Vec::new()
            } else {
                let ops = parse.parse_line(&text, set).map_err(|_| ())?;
                let pieces = HighlightIterator::new(&mut state, &ops, &text, &highlighter);
                colour(pieces, text.trim_end_matches('\n').len())
            };
            self.lines.insert(line, spans);
        }
        self.resume = Some((run.end, (parse, state.path)));
        Ok(())
    }

    fn stop(&mut self) {
        self.syntax = None;
        self.worker = None;
        self.checkpoints.clear();
        self.lines.clear();
        self.resume = None;
    }

    fn start_worker(&mut self, ctx: &egui::Context, rope: &Rope, until: usize) {
        let Some(from) = self.checkpoints.last().cloned() else {
            return;
        };
        let from_line = (self.checkpoints.len() - 1) * STEP;
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (rope, ctx, stop) = (rope.clone(), ctx.clone(), Arc::clone(&cancel));
        thread::spawn(move || parse_ahead(&rope, from_line, from, until, &tx, &stop, &ctx));
        self.worker = Some(Worker { rx, cancel });
    }
}

/// Parses lines `from_line..until` starting from `state`, sending a checkpoint at the start of
/// each `STEP`-th line, in batches.
fn parse_ahead(
    rope: &Rope,
    from_line: usize,
    state: Checkpoint,
    until: usize,
    tx: &Sender<Msg>,
    cancel: &AtomicBool,
    ctx: &egui::Context,
) {
    let set = syntaxes();
    let (mut parse, mut stack) = state;
    let mut batch = Vec::new();
    for line in from_line..until.min(rope.len_lines()) {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if advance(&mut parse, &mut stack, &line_with_break(rope, line), set).is_err() {
            let _ = tx.send(Msg::Failed);
            return;
        }
        if (line + 1) % STEP == 0 {
            batch.push((parse.clone(), stack.clone()));
            // Small batches first, so the screen colours quickly, then fewer messages.
            if batch.len() >= 8 {
                if tx
                    .send(Msg::Checkpoints(std::mem::take(&mut batch)))
                    .is_err()
                {
                    return;
                }
                ctx.request_repaint();
            }
        }
    }
    let _ = tx.send(Msg::Checkpoints(batch));
    ctx.request_repaint();
}

/// Moves the state past one line (with its '\n').
fn advance(
    parse: &mut ParseState,
    stack: &mut ScopeStack,
    text: &str,
    set: &SyntaxSet,
) -> Result<(), ()> {
    if text.len() > MAX_LINE {
        return Ok(());
    }
    let ops = parse.parse_line(text, set).map_err(|_| ())?;
    for (_, op) in &ops {
        stack.apply(op).map_err(|_| ())?;
    }
    Ok(())
}

fn line_with_break(rope: &Rope, line: usize) -> String {
    rope.line(line).to_string()
}

/// The highlighted pieces as spans within the first `len` bytes (the line without its '\n').
fn colour<'a>(
    pieces: impl Iterator<Item = (syntect::highlighting::Style, &'a str)>,
    len: usize,
) -> Vec<Span> {
    let mut at = 0;
    let mut spans = Vec::new();
    for (style, text) in pieces {
        let range = at..(at + text.len()).min(len);
        at += text.len();
        if range.is_empty() {
            continue;
        }
        let c = style.foreground;
        spans.push(Span {
            range,
            color: Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a),
            italic: style.font_style.contains(FontStyle::ITALIC),
            underline: style.font_style.contains(FontStyle::UNDERLINE),
        });
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rope(s: &str) -> Rope {
        Rope::from_str(s)
    }

    #[test]
    fn grammar_by_extension_file_name_or_first_line() {
        let name = |path: Option<&str>, text: &str| {
            Highlight::for_file(path.map(Path::new), &rope(text))
                .name()
                .map(str::to_owned)
        };
        assert_eq!(name(Some("/x/main.rs"), "").as_deref(), Some("Rust"));
        assert_eq!(name(Some("/x/Makefile"), "").as_deref(), Some("Makefile"));
        assert_eq!(
            name(Some("/x/run"), "#!/bin/bash\necho").as_deref(),
            Some("Bourne Again Shell (bash)")
        );
        assert_eq!(
            name(None, "#!/usr/bin/env python3\n").as_deref(),
            Some("Python")
        );
        assert_eq!(
            name(Some("/x/notes.txt"), "hello"),
            None,
            "plain text isn't highlighted"
        );
        assert_eq!(name(Some("/x/data.unknown-ext"), "hello"), None);
    }

    /// Calls `prepare` until `line` is coloured (the worker runs in the background).
    fn colours(h: &mut Highlight, rope: &Rope, line: usize) -> Vec<Span> {
        let ctx = egui::Context::default();
        for _ in 0..1000 {
            h.prepare(&ctx, rope, line..line + 1, true);
            if let Some(spans) = h.spans(line) {
                return spans.to_vec();
            }
            thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("line {line} never got coloured");
    }

    #[test]
    fn state_carries_across_checkpoints_and_edits() {
        // A block comment spanning several checkpoints, then code.
        let mut text = String::from("/*\n");
        text += &"comment\n".repeat(400);
        text += "*/\nfn main() {}\n";
        let mut r = rope(&text);
        let mut h = Highlight::for_file(Some(Path::new("a.rs")), &r);

        let comment = colours(&mut h, &r, 1)[0].color;
        assert_eq!(
            colours(&mut h, &r, 300)[0].color,
            comment,
            "still inside the comment"
        );
        let code = colours(&mut h, &r, 402);
        assert_ne!(code[0].color, comment, "code after the comment");
        assert_eq!(
            code.last().unwrap().range.end,
            "fn main() {}".len(),
            "no span for the '\\n'"
        );

        // Remove the comment's end: everything below becomes comment.
        let end = r.line_to_char(401);
        r.remove(end..end + 3);
        h.invalidate_from(401);
        assert_eq!(colours(&mut h, &r, 401)[0].color, comment);
    }

    #[test]
    fn long_lines_are_left_plain() {
        let text = format!("let x = 1;\n{}\nlet y = 2;\n", "a".repeat(MAX_LINE + 1));
        let r = rope(&text);
        let mut h = Highlight::for_file(Some(Path::new("a.rs")), &r);
        assert!(colours(&mut h, &r, 1).is_empty());
        assert!(
            !colours(&mut h, &r, 2).is_empty(),
            "highlighting goes on after it"
        );
    }
}
