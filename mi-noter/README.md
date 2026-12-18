# mi-noter

A fast, native text editor for Linux, inspired by Notepad++. Opens big files instantly and
stays responsive while you edit them.

## Features

- **Tabs**: open several files; a ● marks unsaved changes, and closing a tab asks before
  anything is lost. A toolbar for New, Open and Save; double-click next to the tabs for a new
  file. Drop files anywhere on the window to open them.
- **Picks up where you left off**: quitting doesn't ask about unsaved work. Your tabs come
  back the next time you start mi-noter, unsaved changes and untitled tabs included (Ctrl+Z
  on a file goes back to what's on disk). Unsaved work is kept a few seconds after you stop
  typing, so even a crash loses next to nothing.
- **One window**: `mi-noter file.txt` (or "Open with") opens the file as a new tab in the
  running mi-noter, and leaves your terminal free right away.
- **Files changed by other programs** reload by themselves; if you have unsaved changes,
  mi-noter asks first. The Tail button on the toolbar follows the end of a growing file,
  like a log.
- **Editing**: line numbers, current-line highlight, mouse and keyboard selection, clipboard,
  undo/redo (a word at a time), automatic indentation, Tab/Shift+Tab to indent selected
  lines, and input methods for languages like Japanese or Chinese.
- **Syntax highlighting** for dozens of languages, picked from the file name or its first
  line (`#!/bin/sh`), in colours that follow the light or dark theme.
- **Find and replace** (Ctrl+F / Ctrl+H): match case, whole word, regular expressions with
  `$1` groups in replacements, all matches highlighted, replace one or all.
- **Find in files** (Ctrl+Shift+F): search a folder, optionally only files like `*.rs`;
  results stream in grouped by file, and a click opens the file at the match.
- **Go to line** (Ctrl+G), **zoom** (Ctrl+wheel, Ctrl+plus/minus, Ctrl+0), **word wrap**
  and **show whitespace** (spaces, tabs and line endings; View menu).
- **Plot data** (Tools menu): chart JSON or CSV from a tab, with time axes and one line per
  value of a column, in a plot tab you can save as PNG.
- **Several carets**: Ctrl+click adds one, Ctrl+Shift+click puts one on each line down (or
  up) to the click; typing and deleting happen at all of them, Esc goes back to one.
- **Keeps your files as they were**: LF or CRLF line endings, the encoding (UTF-8 with or
  without byte order mark, UTF-16, Windows-1252 / Latin-1) and permissions and symlinks are
  kept on save; both encoding and line endings can be changed from the status bar. Binary
  files open read-only rather than being changed.
- **Settings**: light, dark or system theme, font size, tab width, spaces or tabs.

## Install

On x86_64 Linux, this installs (or updates to) the latest release in `~/.local/bin` and adds
it to your app menu and to "Open with" for text files:

```sh
curl -fsSL https://raw.githubusercontent.com/Bean41Dev/mi-apps/main/mi-noter/install.sh | sh
```

To uninstall, delete `~/.local/bin/mi-noter` and `~/.local/share/applications/mi-noter.desktop`
(and `~/.config/mi-noter` for the settings, `~/.local/state/mi-noter` for the recent files,
last session and window size).

### From source

You need a [Rust toolchain](https://rustup.rs). Then, from the root of the
[mi-apps](https://github.com/Bean41Dev/mi-apps) repository:

```sh
cargo install --path mi-noter
mi-noter file.txt
```

Settings are saved to `~/.config/mi-noter/settings`, the Open Recent list, the files open
at quit and the window's size to `~/.local/state/mi-noter/recent`, `session` and `window`.

## More

The [detailed notes](docs/README.md) cover how it works, the code layout, design decisions
and known limitations; [TODO.md](docs/TODO.md) has what's planned next and the
[changelog](docs/CHANGELOG.md) what changed in each version.

## License

Licensed under either of [Apache License, Version 2.0](../LICENSE-APACHE) or
[MIT license](../LICENSE-MIT) at your option.
