# mi-noter: plan

Design decisions are in [README.md](README.md).

## Phase 1 (v0.1): done

Tabs with unsaved-changes prompts, the editor widget, find/replace, go to line, status bar,
command line, settings, `install.sh`. Next: release it with `./release.sh mi-noter`.

## Phase 2

- [x] Syntax highlighting (`syntect`, visible lines only, cached per line)
- [x] Find in files (worker thread, cancellable, streaming results)
- [x] File changed on disk (checked every second, reload or ask)
- [x] Word wrap (View menu, by columns of the monospace font)
- [x] Recent files
- [x] Other encodings (UTF-16 and Windows-1252 / Latin-1, status bar menu)

## Bugs

- [x] Zoom past its limit: the font size stops at 6–72 pt, but the zoom factor keeps growing
      (or shrinking), so after scrolling past the limit you have to scroll back just as far
      before zoom reacts again. Stop the factor at the limits.
- [x] Find in Files results: a match far right in a long line can end up out of view; shift
      the shown part of the line so the match is visible.

## Next (notes of 2026-12-18)

- [x] Code folding: collapse blocks of code and JSON (by indentation, View > Collapse).
- [x] Find in Files: collapse the results per file.
- [x] Find bar: buttons to copy the matches, and to copy the lines with a match.
- [ ] Maybe the same for Find in Files results (lines over 300 chars are stored cut there).
- [x] Status bar: total lines next to the line (`Ln 12/340, Col 5`); clicking it opens Go to
      line.
- [ ] Tools > Generate hashes of text: MD5, SHA-1, SHA-256, SHA-512, CRC32. Of the selection,
      the document or files: to decide.
- [x] Compare files (v1): pick the other tab, side by side, lines marked, editable.
- [x] Highlight all other copies of the selected text faintly (after a double-click or any
      other selection).
- [x] Plot data (v1): JSON / JSON lines / CSV, X / Y / Split by, lines and points, time axis,
      several charts per plot tab, Save as PNG, Copy data as CSV.
- [x] Remember the window size, maximized state and (X11) position.
- [x] Keep unsaved changes and untitled tabs (backups 5 s after the last change, and at
      quit), so quitting doesn't ask and a crash loses at most a few seconds.

## Plot data: later

- [ ] Bars and histograms.
- [ ] Aggregates per time bucket (average, sum, count, min, max per minute / hour / day).
- [ ] Refresh a plot tab from its source tab, and update it live while the source is tailed.
- [ ] Save as SVG (sharp at any size, for documents).
- [ ] Columns pulled out of log lines with a regex (named groups become columns).

## Compare: later

- [ ] Mark the changed words within changed lines.
- [ ] Previous / next difference buttons and keys.
- [ ] Ignore whitespace and case.
- [ ] Copy a block to the other side (arrows between the panes).
- [x] Diff on a thread for huge files.

## Phase 3 (pick from)

Bookmarks, brace matching, document map, macros. Multiple carets: Alt+Shift+drag block
selection, Ctrl+D for the next occurrence.

Done: multiple carets (Ctrl+click, Ctrl+Shift+click for a column).
