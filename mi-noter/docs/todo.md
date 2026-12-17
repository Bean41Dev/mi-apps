# mi-noter: plan

Design decisions are in [README.md](README.md).

## Phase 1 (v0.1)

- [ ] Tabs: New / Open / Save / Save As / Close, ● when unsaved, prompt on close or quit with
      unsaved changes.
- [ ] Editor: monospace, line-number gutter, current-line highlight, mouse and keyboard
      selection (Shift, Ctrl+arrows, Home/End, PgUp/PgDn), clipboard, undo/redo with
      grouping, IME, tab/spaces, auto-indent, zoom (Ctrl+wheel, Ctrl+±, Ctrl+0).
- [ ] Find/Replace bar (Ctrl+F / Ctrl+H): case, whole word, regex (`regex` crate),
      next/prev, replace all, match count, highlight all matches.
- [ ] Go to line (Ctrl+G).
- [ ] Status bar: Ln/Col, selection length, LF/CRLF (kept on save), UTF-8 / BOM; non-UTF-8
      opens read-only with a warning.
- [ ] CLI `mi-noter file…`.
- [ ] Settings: theme (System/Light/Dark via the portal, like mi-tasker), font size, tab
      width, spaces vs tabs. Move the shared code into `mi-kit` first.
- [ ] `install.sh` with a `.desktop` entry for "Open with" (adapt mi-tasker's), then the
      first release.

## Phase 2

- [ ] Syntax highlighting (`syntect`, visible lines only, cached per line)
- [ ] Find in files
- [ ] File changed on disk (inotify, offer reload)
- [ ] Word wrap
- [ ] Recent files
- [ ] Other encodings (Latin-1, UTF-16)

## Phase 3 (pick from)

Column / multi-cursor editing, bookmarks, highlight all copies of the selected word, brace
matching, document map, compare, macros.
