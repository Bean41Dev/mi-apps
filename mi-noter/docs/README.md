# mi-noter: detailed notes

How mi-noter is meant to work and how it's laid out. For a short overview see the
[project README](../README.md); for what's planned and in what order, [todo.md](todo.md).

mi-noter is written in Rust with [egui](https://github.com/emilk/egui) (eframe 0.38), with the
same stack and conventions as mi-tasker. It's inspired by Notepad++, not a clone.

## Status

Skeleton only: `main.rs` opens an empty window with the app id `mi-noter`.

## Design decisions

- **Own editor widget on a rope ([`ropey`](https://crates.io/crates/ropey)), not egui's
  `TextEdit`.** `TextEdit` lays out and hashes the whole text on every change and can't cope
  with big files. Our widget lays out only the visible lines.
- **Performance goals:** large files, highlighting all search matches, and a fast find in
  files (on a worker thread, cancellable, streaming results).
- **Never block the UI:** all file I/O runs off the UI thread.
- **Safe save:** write a temp file and rename it over the original, keep its permissions,
  and follow symlinks (never replace a link with a plain file).
- **File dialogs:** the XDG portal FileChooser over zbus (no GTK, so KDE shows its native
  dialog), plus a small in-app path box as fallback for desktops without a portal (bare
  i3/sway).
- **Encodings:** UTF-8 (with or without BOM) is edited; line endings (LF/CRLF) are kept on
  save. A file that isn't valid UTF-8 opens read-only with a warning, never silently changed.
- **Shared code:** the portal theme watcher, settings load/save, atomic save and the
  settings gear/modal are used by mi-tasker too, so they move into `mi-kit` when mi-noter
  needs them.
- **Out of scope:** hot exit / session restore, printing, spell check, plugins.

## Planned layout

| File | Role |
|---|---|
| `main.rs` | Window, tabs, menus, shortcuts, status bar |
| `settings.rs` | Theme, font size, tab width, spaces vs tabs |
| `doc.rs` | One document: rope, path, line endings, encoding, unsaved flag, undo |
| `editor.rs` | The editor widget |
| `find.rs` | Find/Replace |
| `files.rs` | Background load/save, safe save, portal dialogs |

## Development

Run the workspace checks from [AGENTS.md](../../AGENTS.md) after every change.
