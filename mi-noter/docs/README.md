# mi-noter: detailed notes

How mi-noter works, how it's laid out, and how to work on it. For a short overview see the
[project README](../README.md); for what's planned, [TODO.md](TODO.md).

mi-noter is written in Rust with [egui](https://github.com/emilk/egui) (eframe 0.38), with the
same stack and conventions as mi-tasker. It's inspired by Notepad++, not a clone.

## Features

- **Tabs**: New (Ctrl+N), Open (Ctrl+O, several files at once), Save (Ctrl+S), Save As
  (Ctrl+Shift+S), Close (Ctrl+W, middle click or ✕), Ctrl+Tab / Ctrl+PgUp/PgDn to switch.
  - A toolbar under the menus has New, Open and Save as icons (tooltips name them and their
    shortcuts; Save is greyed out when there's nothing to save). Double-clicking the empty
    space next to the tabs also makes a new file. The icons, and the gear, are from
    [Phosphor](https://phosphoricons.com) (Regular), through `mi_kit::widgets::icon`.
  - After a separator, Word Wrap (an arrow turning back) and Show Whitespace (¶), the same
    settings as in the View menu. Toggles like these (and Aa, W, .* in the find bars) are
    filled in the hover grey while on; the selection blue is kept for choosing one of
    several (tabs, settings).
  - Then Tail (Phosphor's queue icon) follows the end of the file as it
    grows, like `tail -f`: on, it jumps to the end, and every reload (see "Files changed by
    other programs") jumps there again. It's per tab: the button shows pressed only on tabs
    that tail. Greyed out for untitled tabs; not kept in the session.
  - The first file opened replaces the empty "Untitled" tab; opening a file that's already
    open switches to its tab.
  - Files dropped anywhere on the window open like File → Open. winit 0.30 only reports
    drops on X11 (egui's `dropped_files`); on Wayland `wayland.rs` listens on the window's own
    Wayland connection with a thread of its own (like egui's clipboard), accepts
    `text/uri-list` and opens the local files in it. That thread waits at most 100 ms at a
    time and is stopped in `on_exit`, before the window and its connection go away; a drag
    source that never sends its list is given up on after 5 s.
  - ● in the tab and window title marks unsaved changes. Closing a tab with them asks Save /
    Don't Save / Cancel. Quitting (Ctrl+Q or the window's close button) doesn't: unsaved work
    is kept for the next start (see "Last session"). Only if that can't be written, or a
    save is still running, does quitting ask for each unsaved tab, in turn.
- **Editor**:
  - Monospace text with a line-number gutter and current-line highlight.
  - Selection with mouse (click, Shift+click, drag with auto-scroll, double click = word,
    triple click = line) and keyboard (Shift with arrows, Ctrl+arrows by word, Home (first
    non-blank, then column 1), End, Ctrl+Home/End, PgUp/PgDn), Ctrl+A.
  - Clipboard (Ctrl+X/C/V, also from the Edit menu), middle-click paste of the PRIMARY
    selection.
  - Undo/redo (Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z): typing undoes a word at a time, a run of
    Backspace or Delete in one step, Replace all and block indenting in one step.
  - Enter keeps the indentation of the line. Tab inserts a tab or spaces up to the next tab
    stop; with several lines selected Tab/Shift+Tab indent/unindent them. Backspace in
    leading spaces goes back to the previous tab stop.
  - Ctrl+Backspace/Delete delete a word.
  - Several carets: Ctrl+click adds one (Ctrl+click on a caret removes it; a Ctrl+drag after
    it selects with that caret). Ctrl+Shift+click puts one on every line from the caret's
    line to the clicked one, in the clicked column as displayed (tabs line up); a shorter
    line gets it at its end. Typing, Backspace/Delete, Enter, Tab/Shift+Tab, cut and IME
    input happen at every caret as one undo step, which brings all the carets back. The
    arrows, Home/End and word jumps move each caret; carets that meet merge. Copy joins the
    selections with line breaks; a paste with as many lines as there are carets gives each
    its own line. Esc, a plain click, Select All, find, replace and Go to line go back to one
    caret (the main one: the last added, which the view follows).
  - Folding: a line whose next lines are indented further has a ⌄ next to its number (the
    pointer is a hand over it, an arrow over the rest of the line numbers);
    clicking it hides those lines (› then, and "…" after the line) up to the next line
    indented no further, like the closing `}` or `]`, which stays. Works for any indented
    text (code, JSON, YAML, Python, outlines). Up/Down and clicks step over a folded block; a
    caret that goes into it (Right from the line's end, find, Go to line) opens it, and so
    does an edit of the folded line. Folding with carets in the block moves them to the end
    of the folded line. Folds are per tab and not remembered.
  - Change bars next to the line numbers show what differs from the file as last opened or
    saved: green for added lines, blue for changed ones, a small red triangle where lines
    were deleted. They go when saving or undoing back to the saved text. Only on files (not
    untitled tabs); worked out with the compare diff on a thread while there are unsaved
    changes only, so they catch up a moment after typing in a huge file.
  - View > Collapse, also by keys: Alt+Shift+Left collapses one level more, from the deepest
    (every open block whose blocks inside are all collapsed, or that has none);
    Alt+Shift+Right expands one level, from the outermost (the collapsed blocks on screen;
    the ones inside them stay collapsed); Alt+Shift+Up collapses all, Alt+Shift+Down expands
    all. Ctrl+Alt+arrows do the same where the desktop lets them through (KDE does; GNOME
    keeps them for switching workspaces, in a setting its Settings app doesn't show).
  - The other copies of the selected text are highlighted faintly (exact text and case;
    a selection within one line, not just spaces; one selection, not several carets).
    Only the lines on screen are searched, each frame, so there's nothing to keep up.
  - IME: the composition is drawn at the cursor and only becomes text when committed.
  - Zoom: Ctrl+wheel, Ctrl+plus/minus, Ctrl+0; not saved (the font size setting is). It
    stops at 6 and 72 points, so zooming back reacts at once.
  - Word wrap (View > Word Wrap or the toolbar, saved, for all tabs): long lines continue on
    the next screen row, breaking after the last space that fits, or mid-word for a word
    longer than the window. Continuation rows have no line number. Up/Down and PgUp/PgDn move
    by screen rows; Home/End go to the start/end of the whole line. Rows are counted in
    columns (the font is monospace), so the scroll height is known without laying out the
    file. An edit
    recounts only the lines it changed (the document reports the unchanged text before and
    after it). Each line's width is kept too (it doesn't depend on the window), so a new
    window width or zoom only wraps the lines wider than the window: resizing costs about
    as much as without wrap.
  - Show whitespace (View > Show Whitespace or the ¶ button, saved, for all tabs): spaces
    as faint dots, tabs as arrows to the tab stop, and a small `LF`/`CRLF` tag after each
    line that has a line ending: the one saving writes, so a mixed file shows its new one.
    Only the lines on screen are drawn.
- **Find and replace** (Ctrl+F / Ctrl+H, a bar at the bottom):
  - Match case, whole word, regular expression ([`regex`](https://docs.rs/regex) syntax,
    `^`/`$` match at line breaks, `$1`/`${name}` in the replacement).
  - All matches are highlighted; "n of m" shows where the selection is. Enter / F3 next,
    Shift+Enter / Shift+F3 previous, both wrap around. Esc closes the bar.
  - Replace replaces the selected match and moves to the next; Replace all is one undo step.
  - The selection (if on one line) becomes the query when the bar opens.
  - Copy matches puts the matched text on the clipboard, one match per line; Copy lines the
    lines with a match, each once and in order (every line of a match over several).
    "Copied 12 matches" shows until the query changes.
- **Syntax highlighting** with the grammars built into
  [syntect](https://docs.rs/syntect) (Sublime Text's: Rust, C/C++, Python, JavaScript, HTML,
  shell, Markdown, YAML, …). The language is picked from the file extension, then the file
  name (Makefile), then the first line (`#!/usr/bin/env python3`), again after Save As.
  Colours: base16-ocean.dark with the dark theme, InspiredGitHub with the light one.
- **Find in files** (Ctrl+Shift+F or Edit menu, a resizable panel at the bottom):
  - The query has the same Aa / W / .* options as Find. The folder defaults to the current
    file's (Browse… opens the desktop's folder dialog, or the path box without a portal).
    Depth limits the folder levels: 1 searches only that folder, 2 also its subfolders, ∞ (0,
    the default) all of them. The filter takes file name globs (`*.rs, *.toml`, `*` and `?`),
    all files when empty.
  - Searches the files on disk (not unsaved changes in open tabs), skipping hidden folders
    (`.git`…), symlinked folders, binary files (a NUL in the first 8000 bytes) and files over
    256 MB. Files that aren't UTF-8 are searched too, as bytes: their non-ASCII text (é in
    Windows-1252, anything in UTF-16) doesn't match a query typed in the app.
  - Results stream in while it runs, grouped by file with the matches highlighted. Clicking
    a file's heading (⊟ / ⊞ in front) hides or shows its lines; a new search shows all. A line
    whose first match lies beyond the panel's width is shown from shortly before it, with
    "…" in front (lines over 300 chars are stored cut around it). Stop cancels; it stops by
    itself at 100,000 matches.
  - Clicking a line opens the file (or switches to its tab) and selects the match.
- **Go to line** (Ctrl+G).
- **Plot data** (Tools > Plot Data… or the chart button at the end of the toolbar):
  - Reads the tab's text, or a selection of several lines (a single-line selection, like a
    find match, is ignored): JSON (arrays of objects, objects whose values are all objects
    with the key as a column, arrays of numbers or of arrays, found at any depth), JSON
    lines, or CSV/TSV with a header row (`,` `;` or tab, whichever the header has most of).
    Nested values become columns named by their path (`dimensions.0.value`).
  - Columns are numbers, times or text. Times are ISO 8601 text, or seconds or milliseconds
    since 1970 in a column named like a time (`timestamp`, `created_at`, `ts`).
  - The dialog picks the table (biggest first), X (a time column if there is one, else the
    row number), Y (one or more number columns), Split by (a text column: one series per
    value, e.g. per metric name), lines or points, and a new plot tab or an existing one.
  - Plot tabs (`plot1`, `plot2`…) stack their charts; time charts in a tab zoom and pan
    together, with round times on the axis (UTC). Hovering shows the nearest point; clicking
    a legend entry hides that series. "Save as PNG…" captures the charts as drawn;
    "Copy data as CSV" copies chart, series, x, y. The data is copied when plotting, so
    editing the file doesn't change the chart. Plot tabs aren't saved or restored.
- **Compare** (Tools > Compare With… or the columns button at the end of the toolbar), then
  click the tab to compare with (Esc or Cancel stops):
  - A tab (`a.txt ↔ b.txt`) shows both side by side: changed lines in blue, lines only on
    the left in red, only on the right in green, with empty rows so the same text lines up.
    Both sides scroll together; the count of differences is above them.
  - The sides are the tabs themselves: editing here edits them (they show ● as usual) and
    the marks follow. Ctrl+S saves the side last clicked or typed in, as do the Edit menu's
    commands. The sides don't wrap or fold. Compare tabs aren't saved or restored.
- **Status bar**: Ln/Col of the main caret with the total lines (`Ln 12/340, Col 5`; a click
  opens Go to line), how many carets when there are several,
  selection length (and lines), zoom, Read-only, line endings (LF,
  CRLF, or "Mixed → CRLF"; a click opens a menu upwards to save with LF or CRLF from now on,
  which makes the file unsaved), the encoding (UTF-8, UTF-8 BOM, UTF-16 LE/BE,
  Windows-1252; a click opens the same kind of menu to save in another), the language, and
  a spinner while files are being read.
- **Open Recent** (File menu): the last files opened or saved (20 by default, 0–50 in
  Settings), newest first, home folder shown as `~`, and Clear Recent. Files opened from Find
  in Files results aren't added (saving one does add it). A file that's gone since shows the
  usual "Couldn't open" message and leaves the list. Kept in `$XDG_STATE_HOME/mi-noter/recent`
  (normally `~/.local/state`, where XDG puts history), one path per line, written in the
  background.
- **Command line**: `mi-noter file…` opens each file; a name that doesn't exist yet opens an
  empty tab that's created on save. Started from a terminal, mi-noter starts again in the
  background (its own session, no terminal output) and the terminal is free at once; debug
  builds stay in the foreground so their output shows.
- **One window**: the first mi-noter listens on `$XDG_RUNTIME_DIR/mi-noter-<display>.sock`
  (`instance.rs`). A later launch ("Open with", the command line) hands its files over there,
  with its activation token first and then absolute paths, each ending in NUL, and exits once
  the running one answers; that one opens them as tabs and comes to the front (a launch
  without files only does that). No answer within 3 s: the launch opens a window of its own.
  A socket left behind by a crash is replaced. On quit the socket is removed first, so the
  restart after an update doesn't hand its files to the quitting window.
  - Coming to the front: on X11 egui's Focus command. On Wayland winit's `focus_window` does
    nothing, so `wayland.rs` activates the window through xdg-activation with the token the
    launch had in `$XDG_ACTIVATION_TOKEN` (set by file managers, launchers, KRunner). Without
    one it asks for a token itself, which KWin refuses (the requester isn't the active
    window), so the window is only highlighted in the task bar.
- **Last session**: the tabs open when mi-noter quits (tab order and the active tab) open
  again at the next start. Started with files ("Open with", the command line), those open
  after the session's tabs (one that's among them just becomes active), and the last one is
  active: they wait for the session so the tab order stays as it was. Files are
  restored one after another to keep their order; one that's gone since is skipped
  quietly; restored files don't reshuffle Open Recent. Plot tabs and empty untitled tabs
  aren't kept.
  - Unsaved work, like Notepad++'s session snapshot, kept along the way: 5 seconds after
    the last change (`KEEP_AFTER`; another change waits again), a snapshot is written in the
    background: the text of each unsaved tab that changed since its last backup (a tab's
    `kept` notes which `doc.version`, line ending and encoding its backup holds) to
    `$XDG_STATE_HOME/mi-noter/backup/<pid>-<tab id>`, then the session file, then the
    backups it no longer names are deleted. A change is noticed by hashing what the session
    would hold (`keep_key`) each frame. One writer thread (`session::Keeper`) takes the
    snapshots in turn, so a later one always lands last. A crash loses at most the last
    5 seconds.
  - Quitting sends a last snapshot (usually just the session file) and waits for it, then
    the window closes without asking. At the next start an untitled tab gets its text back;
    a file is opened from disk and then gets the backup's text as one edit, so it shows
    unsaved and Ctrl+Z returns to the file on disk. Its line ending and encoding come back
    too, and a restored tab uses its backup as it is (nothing is rewritten). A file that's
    gone since comes back under its name with the unsaved text.
  - `$XDG_STATE_HOME/mi-noter/session` has one tab per line, `*` before the active one: a
    file is its path; a tab with unsaved text is `+`, line ending, encoding, backup path and
    file path (empty for untitled), tab-separated. Session files from before still load.
  - The window's size and whether it was maximized come back too (maximized keeps the size
    from before, for un-maximizing), and on X11 its position: `$XDG_STATE_HOME/mi-noter/window`
    (`width`, `height`, `x`, `y`, `maximized`). The size is egui's viewport size, followed
    every frame (`session::Window`), since on Wayland winit reports no window rectangle.
- **Files changed by other programs** (git, a build, another editor): a background thread
  looks at the open files every second (modification time, size, inode; `files::Stamp`), so
  a tool that replaces the file instead of writing into it is noticed too, and it works on
  network drives where inotify doesn't. Our own saves record the new stamp and never count.
  - No unsaved changes: the tab reloads quietly. The reload is one undo step (Ctrl+Z gets
    the old text back) that replaces only the part that differs, so a growing log costs
    just its new lines and the cursor stays on the same text.
  - Unsaved changes: a bar above the text offers Reload (Ctrl+Z brings the changes back) or
    Keep mine (not asked again for that version; saving overwrites it).
  - Deleted or moved: Close, or Keep, which marks the tab unsaved so Save writes it back.
- **Updates**: at start (unless turned off in Settings) mi-noter asks GitHub for a newer
  release. If there is one, the version next to the gear turns into a link with ↑ in front.
  Clicking the version opens the Updates window:
  - the status, a link to the release notes, and Check now when nothing newer is known;
  - **Update to x.y.z** downloads the release, checks its `.sha256`, and replaces the binary
    mi-noter was started from (atomically, like `install.sh`);
  - **Restart now** quits the normal way (unsaved work is kept) and starts the new version
    with the tabs that were open.
- **Settings** (gear icon): theme (System/Light/Dark, System follows the desktop live through
  the XDG portal), font size 8–32, tab width 2/4/8, indent with spaces or tabs, recent files
  (how many Open Recent lists, 0–50; a lower number trims the list right away), check for
  update on start. Saved to `$XDG_CONFIG_HOME/mi-noter/settings` as `theme`, `font_size`,
  `tab_width`, `insert_spaces`, `recent_files` and `check_updates` lines.

## Build and run

From the workspace root:

```sh
cargo run -p mi-noter -- file.txt      # debug
cargo build --release -p mi-noter      # -> target/release/mi-noter
cargo install --path mi-noter          # -> ~/.cargo/bin/mi-noter
```

`install.sh` also writes a `.desktop` entry with `MimeType=text/plain` and `%F`, so mi-noter
shows up under "Open with" for text files. Publishing a release is covered in
[release.md](../../docs/release.md).

## Layout

| File | Role |
|---|---|
| `main.rs` | App shell: tabs, menus, shortcuts (`SHORTCUTS` → `Command` → `App::run`), status bar, the close/quit queue and its "Save changes?" prompt, keeping and restoring unsaved tabs (`back_up`, `apply_backup`), Go to line, path box, settings modal |
| `wayland.rs` | What winit doesn't do on Wayland, on a thread with the window's connection (`Wayland`): dropped files (`text/uri-list`) and coming to the front (xdg-activation) |
| `doc.rs` | `Doc`: rope, path, line ending, encoding, read-only reason, selection, undo/redo groups and the saved state |
| `editor.rs` | The editor widget: drawing visible lines, hit testing, keyboard/mouse/clipboard/IME input, indenting, word movement |
| `find.rs` | `Query` → regex, `find_all` on a worker thread, the find bar, replace one/all, `step` to the next/previous match |
| `highlight.rs` | `Highlight`: picking the grammar, the checkpoint worker, colouring visible lines, the per-line colour cache |
| `instance.rs` | One window: the socket, handing files to the running mi-noter, and taking them there |
| `files.rs` | Background jobs (load, reload, save, file dialogs) reporting through a channel; the watcher for files changed on disk (`Stamp`); `decode`/`encode` (encodings, BOMs, CRLF) |
| `portal.rs` | XDG desktop portal FileChooser over zbus (OpenFile, SaveFile), `file://` URI decoding |
| `recent.rs` | `Recent`: the Open Recent list, its file, background saves that never let an older list win |
| `search.rs` | Find in Files: the folder walker and search workers (`Search`), matching lines in editor columns (`find_lines`), file globs, the panel and its results list (`FindInFiles`) |
| `session.rs` | `Session`: the tabs open at quit (files and backups of unsaved text) and the active one, read at start and written on exit; the window's size (`Window`) |
| `compare.rs` | Compare: the line diff (with [`similar`](https://docs.rs/similar)) into each side's marks and empty rows (`editor::Diff`), the compare tab (`CompareTab`) and its two panes scrolling together |
| `plot.rs` | Plot Data: JSON / JSON lines / CSV into `Table`s with column kinds, ISO times, the dialog (`Dialog` → `Chart`), plot tabs (`PlotTab`, drawn with [`egui_plot`](https://docs.rs/egui_plot)) and the time axis grid |
| `settings.rs` | `Settings`: load, parse, save |

Shared with mi-tasker through `mi-kit`: the theme and its portal watcher, the settings file,
`write_atomic`, the gear button and settings modal, the update check and version label.

## Design notes

- **Own editor widget on a rope** ([`ropey`](https://docs.rs/ropey)), not egui's `TextEdit`,
  which lays out and hashes the whole text on every change. Only the visible lines are laid
  out (egui caches each line's galley), so a frame costs the same for a 10-line file and a
  2-million-line one (measured: about 0.2 ms per frame while typing in a 116 MB file, release
  build).
  - The text is stored with `\n` only. ropey is built without `unicode_lines`, so `\n` is the
    only line break and a lone `\r` stays an ordinary character.
  - Tabs are expanded to spaces for display; `display_col`/`char_col` map between chars and
    columns, and egui's galley gives the x of each column (so wide characters are right).
  - The horizontal scroll range is the widest line seen so far (measured on load, then
    widened as lines are drawn); it doesn't shrink until the file is reopened.
  - All tabs share one widget id, so the keyboard focus stays on the editor when switching
    tabs; each tab keeps its own scroll position.
- **Syntax highlighting on the lines on screen.** A grammar's state at a line depends on every
  line above it, so:
  - a worker thread parses a snapshot of the text from the top and keeps the state every 32
    lines (a checkpoint), but only up to 2000 lines past the view, so typing near the top of a
    huge file doesn't keep a core busy parsing to the end;
  - a visible line is coloured from the nearest checkpoint above it (at most 31 lines to
    parse first), or from where the last coloured run stopped, and its colours are cached;
  - an edit (from the editor, the find bar or undo) reports its first changed char
    (`Doc::take_changed_from`); checkpoints and cached lines from that line down are dropped;
  - measured on a 1-million-line Rust file (release build): about 0.3 ms per frame scrolling
    down, 1.4 ms scrolling up, 2.5 ms to recolour after a keystroke; the worker parses about
    15,000 lines a second;
  - syntect uses its pure-Rust regex backend: with Oniguruma the parser state can't be sent
    between threads.
- **Undo** records each edit as (position, removed text, inserted text) in groups. A document
  is unsaved when the top undo group isn't the one that was on top when it was last saved, so
  undoing back to the saved text clears the ●. Typing never merges into the saved group.
- **Never block the UI.** Reading, saving, the file dialogs and the search for all matches
  run on background threads. Saving takes a snapshot of the rope (cloning is O(1)), so editing
  can go on meanwhile; the save marks the document saved only for that snapshot.
- **Search** reruns whenever the text or the query changes, cancelling the previous run;
  stale highlights stay up until the new results arrive. Next/Previous and Replace wait until
  the results match the current text, so they never act on old positions.
- **Find in Files** runs one walker thread (sorted folder listings) feeding a bounded queue,
  and one search thread per core taking files from it; each finished file with matches is
  sent to the panel at once, so results show up while the search goes on. It searches raw
  bytes (`regex::bytes`), and converts match positions to the editor's char columns the way
  `files::decode` reads the file (BOM dropped, invalid UTF-8 as one replacement char, CRLF).
  Measured: 22,666 files (556 MB, files already in the disk cache) in 0.2 s, the first result
  after 2 ms.
- **Safe save** (`mi_kit::fs::write_atomic`): temp file + fsync + rename, keeping the
  permissions and group; symlinks are followed so they stay links; files with other hard
  links, other owners, or in folders we can't create files in are written in place instead.
- **Encodings** (`files::decode_text`, `encode`): a byte order mark decides (UTF-8, UTF-16
  LE/BE); without one, valid UTF-8 is UTF-8, a file with NUL bytes is binary, and anything
  else is Windows-1252 (Latin-1 and the 32 chars Windows adds; the 5 bytes it leaves
  undefined keep a control char, so every byte reads and writes back the same). Binary files
  and broken UTF-16 / BOM-marked UTF-8 open read-only, with replacement characters. Saving
  writes the file's encoding (UTF-16 always with its BOM); a char it has no bytes for (e.g.
  "→" in Windows-1252) stops the save with a message, leaving the file as it was.
- **File dialogs** go through the XDG portal, so KDE and GNOME show their own dialog without
  GTK. If the portal isn't there (bare i3/sway), a small in-app box asks for the path.
- **Fonts:** eframe's system font fallback provides glyphs (CJK, Arabic…) that egui's built-in
  fonts lack.

## Development

Run the workspace checks from [AGENTS.md](../../AGENTS.md) after every change.

- The editor tests in `editor.rs` drive the real widget in a headless `egui::Context` with
  raw input events (typing, keys, clicks, IME), so input handling is tested without a window.
- `main.rs` tests cover the close/quit queue and a real save to a file under `/tmp`.
- For visual checks, follow the self-screenshot recipe in mi-tasker's
  [docs](../../mi-tasker/docs/README.md#development).

## Known limitations

Marked `shortcut:` in the code:
- Lines are laid out whole, so a single huge line (minified files) is slow to draw.
- Typing at several carets is one undo step per keystroke, not per word as with one caret.
- The file dialog isn't attached to the window (eframe doesn't expose its handle).

Syntax highlighting:
- Jumping far into a big file shows plain text until the worker has parsed down to it (about
  15,000 lines a second).
- Lines longer than 10,000 bytes aren't highlighted (grammars get very slow on them); the
  lines after them are, from the state before the long line.
- The language can't be chosen by hand yet, and the colour schemes are fixed.

Also:
- A file with mixed line endings is saved with the majority ending everywhere (the status bar
  says so).
- Started from a terminal that doesn't pass an activation token (Ghostty, for one) while
  mi-noter runs, the file opens as a tab but the window is only highlighted in the task bar:
  on Wayland only the compositor decides, and it wants a token from what you last used.
- Encodings: UTF-16 without a byte order mark opens as binary, and other single-byte
  encodings (Cyrillic, Greek, Central European) as Windows-1252, so their letters look wrong
  (saving still writes the same bytes back).
- Word wrap counts every char as one column, so wide chars (CJK, emoji) can run past the
  window's edge.
- Find in Files searches what's on disk, so unsaved changes in open tabs aren't found, and
  it doesn't read `.gitignore` (it only skips hidden folders).
- The window's position comes back on X11 only (Wayland doesn't let apps place windows), and
  as saved, so a window last on a monitor that's gone opens off screen there.
- Unsaved work is kept 5 seconds after the last change, so a crash or power cut can lose
  the last few seconds; a tab's whole text is written each time (slow for huge files). A
  file changed by another program while mi-noter was closed gets the unsaved text on top
  without a warning (Ctrl+Z shows the new version on disk).
- Compare marks whole lines (not the changed words in them). Its marks and the change bars
  are worked out on a thread after each edit (a moment late in huge files, and cut short
  after 2 s for huge, very different ones, which marks more than needed). Folds made in a
  tab open when its text is edited in a compare tab.
- Plot data: times show in UTC; the data is read on the UI thread (tens of ms for a few MB);
  records holding long arrays make very wide tables; Save as PNG captures what's on screen
  (scrolled-away charts aren't in it).
