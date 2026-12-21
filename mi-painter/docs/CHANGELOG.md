# Changelog

User-visible changes to mi-painter. Versions are tagged `mi-painter-v<version>`.

## Unreleased

## 0.2.0 (2026-12-21)

### Added

- The mouse wheel over a number field (brush size, fill tolerance, rotate angle, JPEG
  quality, picture and canvas size) turns it up or down, one step per notch.
- Text tool (T): click and type in your desktop's font, with Enter for new lines; size,
  colour and smooth edges can change while typing, and the handle at the bottom right
  moves it.

### Changed

- The pointer over the picture is a plain cross; only the brush and eraser show a circle,
  their size.
- Each tool keeps its own size: changing the brush no longer changes the line, shapes or
  eraser.

## 0.1.0 (2026-12-19)

### Added

- The first version: pencil, brush, eraser, line, rectangle, ellipse, fill and colour picker
  tools; selections (rectangles, added together, taken away, inverted) to move, resize,
  rotate, copy, cut, paste, erase and crop; primary and secondary colours with a palette
  and hex codes; undo and redo; zoom and pan with a pixel grid; resize, canvas size,
  rotate (any angle) and flip; open and save PNG, JPEG and BMP, with Open Recent; paste
  screenshots from the clipboard, also as a new picture; drop files to open them; the
  window remembers its size.
