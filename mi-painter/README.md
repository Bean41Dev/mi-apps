# mi-painter

A simple, native paint program for Linux: draw, fill, cut and paste, crop and resize, without
a maze of menus.

## Features

- **Tools**: select (rectangle), pencil (exact pixels), brush, eraser, line, rectangle,
  ellipse, fill bucket, colour picker and text. Each has a key (B for brush, E for eraser…),
  shown when you point at it.
- **Text**: click where it goes and type, in your desktop's font; Enter starts a new line,
  Esc or a click elsewhere finishes. While typing, size, colour and smooth edges can change,
  and the handle at the bottom right of the text moves it.
- **Two colours**: the left mouse button paints in the primary colour, the right one in the
  secondary. Pick them from the palette (left or right click) or the colour picker, which
  takes hex codes too; X swaps them. Half-transparent colours work everywhere.
- **Shapes** as an outline, filled, or both (outline and fill in your two colours), with
  smooth or hard edges. Shift draws squares, circles and lines at 15° steps.
- **Number fields** (sizes, tolerance, angle, quality) go up and down with the mouse wheel.
- **Selections**: drag to select, then drag the selection to move it (with Ctrl to move a
  copy), cut, copy, paste, erase or crop to it, or invert it (Ctrl+I) to select everything
  else. Shift+drag adds to the selection, Alt+drag takes away from it. The handle in the
  middle moves it, or with Shift resizes and with Alt rotates it. Painting stays inside the
  selection.
- **Clipboard**: paste screenshots and images copied from other apps; they float where you
  can see them, ready to drag into place, or become a new picture (Ctrl+Alt+V). Copy puts
  the selection (or the whole picture) on the clipboard.
- **Undo and redo** for everything, a whole stroke at a time.
- **Zoom** with Ctrl+wheel around the pointer, Ctrl+plus/minus, actual size (Ctrl+0) and fit
  to window (Ctrl+B); a pixel grid for close-up work. The wheel and the middle button pan.
- **Image**: resize (with smooth scaling), canvas size (with where the picture goes), rotate
  (45° steps or any angle, with a preview), flip, crop to selection.
- **Files**: open and save PNG, JPEG (with a quality choice) and BMP; Open Recent; drop
  files on the window to open them. Asks before unsaved changes are lost. The window
  remembers its size.
- **Settings**: light, dark or system theme.

## Install

On x86_64 Linux, this installs (or updates to) the latest release in `~/.local/bin` and adds
it to your app menu and to "Open with" for PNG, JPEG and BMP pictures:

```sh
curl -fsSL https://raw.githubusercontent.com/Bean41Dev/mi-apps/main/mi-painter/install.sh | sh
```

To uninstall, delete `~/.local/bin/mi-painter` and
`~/.local/share/applications/mi-painter.desktop` (and `~/.config/mi-painter` for the
settings).

### From source

You need a [Rust toolchain](https://rustup.rs). Then, from the root of the
[mi-apps](https://github.com/Bean41Dev/mi-apps) repository:

```sh
cargo install --path mi-painter
mi-painter picture.png
```

Settings are saved to `~/.config/mi-painter/settings`.

## More

The [detailed notes](docs/README.md) cover how it works, the code layout, design decisions
and known limitations; [TODO.md](docs/TODO.md) has what's planned next and the
[changelog](docs/CHANGELOG.md) what changed in each version.

## License

Licensed under either of [Apache License, Version 2.0](../LICENSE-APACHE) or
[MIT license](../LICENSE-MIT) at your option.
