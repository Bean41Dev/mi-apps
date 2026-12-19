# Changelog

User-visible changes to mi-noter. Versions are tagged `mi-noter-v<version>`.

## Unreleased

## 0.15.1 (2026-12-19)

### Fixed

- No longer freezes at start (for up to 25 s, or until killed) when the desktop's portal
  service is stuck, as GNOME's sometimes is: the window opens and picks up the light or dark
  theme once the portal answers.

## 0.15.0 (2026-12-19)

### Added

- Compare (Tools > Compare With… or the columns button): click another tab to see both side
  by side, the different lines marked and the same ones lined up, scrolling together. You
  can edit both sides there; Ctrl+S saves the side you're in.
- Change bars next to the line numbers: green for lines added, blue for lines changed, a red
  mark where lines were deleted since the file was opened or saved.

## 0.14.0 (2026-12-18)

### Added

- Plot data (Tools > Plot Data… or the chart button): chart JSON, JSON lines or CSV from the
  open tab, with a time axis, one line per value of a column (Split by), several charts per
  plot tab, Save as PNG and Copy data as CSV.
- The window opens at the size it had when you quit, maximized if it was (and on X11 at the
  same place).
- Quitting no longer asks about unsaved changes: they're kept, with untitled tabs, and come
  back at the next start. On a file, Ctrl+Z goes back to what's on disk. They're kept 5
  seconds after you stop typing too, so a crash loses at most those seconds.

## 0.13.0 (2026-12-18)

### Added

- Show whitespace (the ¶ button, or View > Show Whitespace): spaces as dots, tabs as
  arrows, and `LF`/`CRLF` at the end of each line.

## 0.12.0 (2026-12-18)

### Added

- UTF-16 and Windows-1252 (Latin-1) files open and save in their encoding. Before, files
  that weren't UTF-8 opened read-only; now only binary files do.
- Click the encoding in the status bar to save in another one (UTF-8, UTF-8 BOM, UTF-16 LE
  or BE, Windows-1252). A character the chosen encoding can't hold stops the save with a
  message instead of being lost.

## 0.11.0 (2026-12-18)

### Added

- Selecting text (a double-click, a drag) faintly highlights its other copies on screen.

### Fixed

- Copy matches and Copy lines wait for a search to finish after an edit, instead of copying
  from where the matches were before it.

## 0.10.0 (2026-12-18)

### Added

- Find bar: Copy matches copies every match, one per line; Copy lines copies each line that
  has a match.

## 0.9.1 (2026-12-18)

### Changed

- Collapse and expand also have Alt+Shift+arrows, which work on GNOME (it keeps
  Ctrl+Alt+arrows for switching workspaces). The View > Collapse menu shows these.

## 0.9.0 (2026-12-18)

### Added

- Code folding: click the ⌄ next to a line number to hide the indented lines below it (code,
  JSON and any indented text); click › to show them again. View > Collapse and the keys
  Ctrl+Alt+Left / Right collapse or expand one level at a time, Ctrl+Alt+Up / Down all.

### Changed

- The pointer is an arrow over the status bar, not a text cursor.
- Click the line endings in the status bar (LF, CRLF) to change them: saving then writes
  the chosen ones on every line.

## 0.8.0 (2026-12-18)

### Added

- Find in Files: click a file's heading (with − / + in front) to hide or show its results.

### Changed

- Scroll bars keep their full size instead of staying thin until you point at them.
- The status bar shows the total number of lines (`Ln 12/340, Col 5`); clicking it opens Go
  to line.

### Fixed

- Zooming past the smallest or largest text size no longer needs as much zooming back
  before the size changes again.
- Find in Files shows matches that lie far right in a line: the line is shown from shortly
  before the match.

## 0.7.0 (2026-12-17)

### Added

- Several carets: Ctrl+click adds a caret (or removes one), Ctrl+Shift+click puts a caret on
  every line down (or up) to the click, in that column. Typing, deleting, Enter, Tab, cut,
  copy and paste work at all of them; Esc goes back to one.

### Changed

- Menus and dialogs have small corners, like the buttons, instead of round ones.
- Toolbar and settings icons are from the Phosphor icon set, so they all share one style.
- Buttons that stay on (Word Wrap, Tail, and Match case, Whole word and Regular expression in
  the find bars) show "on" in the hover grey instead of bright blue.
- Release downloads include `THIRD-PARTY.md`, the licences of the bundled components.

## 0.6.0 (2026-12-17)

### Added

- Word wrap: View > Word Wrap or the new toolbar button breaks long lines at the window's
  width, after the last space that fits. Up and Down move through the wrapped rows. The
  choice is remembered.

### Fixed

- Go to line: Enter now goes to the line (it did nothing). The same fix applies to
  typing a path when no file dialog is available.
- Opening a file while mi-noter isn't running (from a terminal or "Open with") brings back
  the files that were open last time too, instead of only that file.

## 0.5.0 (2026-12-17)

### Added

- Drop files anywhere on the window to open them.
- Opening a file while mi-noter runs (from a terminal or "Open with") adds a tab to that
  window instead of opening another one, and brings it to the front (from a terminal that
  doesn't pass an activation token, it's highlighted in the task bar instead).

### Changed

- Started from a terminal, mi-noter no longer keeps the terminal busy.

## 0.4.0 (2026-12-17)

### Added

- Find in Files (Ctrl+Shift+F): search a folder (optionally only some file types, and only so
  many folder levels deep), with results streaming in as it searches; click a result to open
  the file at the match.
- Settings: how many files Open Recent lists (20 by default).
- The files open when mi-noter quits open again at the next start (not unsaved changes yet).
- Files changed by another program reload by themselves; with unsaved changes, a bar asks
  first (Reload or Keep mine). A deleted file can be kept open and saved again.
- Tail button on the toolbar: follows the end of a growing file (a log), per tab.

### Changed

- Files opened from Find in Files results don't go into Open Recent.
- Going to a find result, Go to line and paging jump straight there instead of scrolling
  there in an animation.

## 0.3.0 (2026-12-17)

### Added

- Syntax highlighting for dozens of languages, picked from the file name or first line; the
  language is shown in the status bar.
- A toolbar with New, Open and Save buttons.
- Double-clicking the empty space next to the tabs makes a new file.
- File > Open Recent: the last 10 files opened or saved.

### Changed

- Text fields, buttons and tabs have small corners again instead of pill shapes.
- Each tab is a box with its close ✕ inside, so it's clear which tab a ✕ closes.

### Fixed

- Scrolling with the mouse wheel or touchpad no longer jumps back to the cursor on Wayland.

## 0.2.0 (2026-12-17)

### Added

- Updates from inside the app: an ↑ before the version (top right) when a newer release is
  out; clicking the version shows the release notes link and updates mi-noter in place, then
  restarts it with the same files open.
- Settings: "Check for update on start" (on by default).

## 0.1.0 (2026-12-17)

First release.

- **Tabs**: new, open (several files at once), save, save as, close; ● marks unsaved
  changes, and closing or quitting asks before anything is lost.
- **Editing**: line numbers, current-line highlight, mouse and keyboard selection, clipboard
  (including middle-click paste), undo/redo a word at a time, automatic indentation,
  Tab/Shift+Tab on selected lines, input methods (IME), zoom.
- **Find and replace**: match case, whole word, regular expressions with `$1` groups, all
  matches highlighted, replace one or all.
- **Go to line**, and a status bar with line/column, selection, line endings and encoding.
- **Files stay as they were**: LF/CRLF and the UTF-8 byte order mark are kept on save, so are
  permissions, group and symlinks; files that aren't UTF-8 open read-only.
- Native file dialogs through the desktop portal, with a path box where there's none.
- `mi-noter file…` from the command line, and "Open with" for text files after `install.sh`.
- **Settings**: light, dark or system theme, font size, tab width, spaces or tabs.
