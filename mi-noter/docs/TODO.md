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
- [ ] Other encodings (Latin-1, UTF-16)

## Phase 3 (pick from)

Bookmarks, highlight all copies of the selected word, brace matching, document map, compare,
macros. Multiple carets: Alt+Shift+drag block selection, Ctrl+D for the next occurrence.

Done: multiple carets (Ctrl+click, Ctrl+Shift+click for a column).
