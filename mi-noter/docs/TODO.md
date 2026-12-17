# mi-noter: plan

Design decisions are in [README.md](README.md).

## Phase 1 (v0.1): done

Tabs with unsaved-changes prompts, the editor widget, find/replace, go to line, status bar,
command line, settings, `install.sh`. Next: release it with `./release.sh mi-noter`.

## Phase 2

- [x] Syntax highlighting (`syntect`, visible lines only, cached per line)
- [ ] Find in files (worker thread, cancellable, streaming results)
- [ ] File changed on disk (inotify, offer reload)
- [ ] Word wrap
- [ ] Recent files
- [ ] Other encodings (Latin-1, UTF-16)

## Phase 3 (pick from)

Column / multi-cursor editing, bookmarks, highlight all copies of the selected word, brace
matching, document map, compare, macros.
