# mi-painter: detailed notes

How mi-painter works, how it's laid out, and how to work on it. For a short overview see the
[project README](../README.md); for what's planned, [TODO.md](TODO.md).

mi-painter is written in Rust with [egui](https://github.com/emilk/egui) (eframe 0.38), with
the same stack and conventions as the other mi-apps. The aim: a paint program that is simple
to use, then grows a few well-chosen extras (layers, adjustments, effects) without becoming
complicated.

## Features

- **One picture per window.** New (Ctrl+N, a size and a white or transparent background),
  Open (Ctrl+O, the desktop's file dialog showing PNG, JPEG and BMP), Save (Ctrl+S), Save As
  (Ctrl+Shift+S). Opening several files, from the dialog, the command line or a drop, opens
  the first here and the others in new windows. New, Open, dropping a file and closing the
  window ask Save / Don't Save / Cancel when there are unsaved changes (● in the title).
  - Open Recent (File menu): the last 10 files opened or saved, newest first, home folder
    as `~`, and Clear Recent. A file that's gone since leaves the list when opened. Kept in
    `$XDG_STATE_HOME/mi-painter/recent` (`mi_kit::recent`); each window reads it again
    before adding, so windows don't drop each other's files.
  - The window opens at the size and place it had when the last one closed, maximized if it
    was (`mi_kit::window`, `$XDG_STATE_HOME/mi-painter/window`; the place only on X11).
  - Started from a terminal, a release build frees the terminal at once
    (`mi_kit::launch`). Files dropped on the window open like Open: egui's `dropped_files`
    on X11, `mi_kit::wayland` on Wayland.
  - Save As adds `.png` to a name without a known extension. JPEG asks the quality (1–100,
    90 at first) and says that transparent parts become white. Saving uses `write_atomic`.
- **Tools** (left strip; keys S P T B E L R O F K):
  - Select: drag a rectangle; a click without dragging deselects (so do Esc and Ctrl+D).
    Shift+drag adds the rectangle to the selection, Alt+drag takes it away, also when
    starting inside the selection; the rectangle shows dashed while dragging and is
    combined on release (a click with Shift or Alt changes nothing). The toolbar says which
    while the key is held. A combined selection's bounds shrink to the selected pixels.
    Dragging inside the selection lifts its pixels (leaving transparency) and moves them;
    with Ctrl it lifts a copy. They float until put down (another tool, deselect, undo,
    save), so all the dragging is one undo step.
    The handle in the middle of the selection (the same size at any zoom): dragging it
    moves, Shift+drag resizes around the middle (the edges follow the pointer: across for
    the width, down for the height), Alt+drag rotates clockwise by moving sideways, half a
    degree per screen point. Ctrl does it to a copy. The pointer shows which, and the
    toolbar shows the size or angle while dragging. Every resize and turn is made again
    from the pixels as lifted, so adjusting more never blurs them more; the shape (also a
    masked one) goes through the same transform, kept where at least half covered. On the
    handle, Shift and Alt mean resize and rotate, not add and take away.
    Invert selection (the button in the Select tool's options, enabled while there is a
    selection; Edit menu, Ctrl+I) selects every other pixel, so a selection can be any
    shape: a `Selection` is its bounds plus a mask (none for a plain rectangle), and its
    outline (the edges between selected and other pixels, joined into runs) is worked out
    once when it changes. Moving, copying (unselected pixels transparent), erasing,
    cropping (to the bounds) and painting all follow the mask; the fill bucket treats
    unselected pixels as walls.
  - Pencil: one pixel, exactly the colour (no blending), with Bresenham lines between
    pointer samples.
  - Brush and eraser: round, sized (1–500 px, [ and ] or the wheel over the field change
    it), smooth or hard edges. A stroke keeps how much it has covered each pixel and only
    raises that, so overlaps and slow drags don't build up darker; half-transparent colours
    stay even. The eraser makes pixels transparent. Every number field steps by one per
    wheel notch (`wheel` in `main.rs`; touchpads add up to whole lines). Each sized tool
    keeps its own size (`App.sizes`, swapped in `set_tool`; not saved between runs).
  - Line, rectangle, ellipse: drawn again from the original pixels while dragging. Line has
    round ends; rectangles and ellipses cover the pixels from the press to the pointer and
    are outline, filled, or both (outline in the button's colour, inside in the other one).
    Shift: 15° steps for lines, squares and circles. Endpoints snap to pixel centres, so
    1-pixel shapes are crisp.
  - Fill: the connected area of similar colour, with a tolerance (0–100 %, compared with
    premultiplied alpha, so every fully transparent pixel counts as the same colour).
  - Colour picker: sets the colour of the button clicked.
  - Text (T): a click puts the top left of the text there; letters, Enter (a new line),
    Backspace and pasted text go into it, and the tool keys don't switch tools meanwhile.
    The desktop's sans-serif font (`fc-match sans-serif`, egui's own without fontconfig),
    drawn with `ab_glyph` from the original pixels at each change, baselines on whole
    pixels; touching letters take the most coverage, so they don't overlap darker. Size
    (default 24 px, the line height), colour (of the button clicked, or picked meanwhile)
    and smooth edges apply while typing. Esc, a click elsewhere, another tool, undo or
    saving finish it: one undo step (none if empty). A dashed box and a caret show it; the
    round handle just off the box's bottom right corner drags the text by whole pixels
    while typing (the same handle as a selection's, Move pointer over it).
  - Painting stays inside the selection, when there is one.
- **Colours**: primary (left button) and secondary (right button) under the tools; a click
  opens egui's colour picker (alpha included) with a Hex field under it (`#RRGGBB`, `#RGB`,
  or `#RRGGBBAA` with opacity; it follows the picker while not typed in). X swaps them.
  The palette under the picture has 28 colours, transparent included; left click sets the
  primary, right click the secondary.
- **Clipboard**: Ctrl+C / Ctrl+X copy (and cut) the selection, or the whole picture without
  one; Delete erases the selection. Ctrl+V (or Edit > Paste) pastes an image: it floats at the
  top left of the view, selected, with the Select tool on, to drag into place. An image
  bigger than the picture asks first: make the canvas bigger (the new space in the secondary
  colour, the image at the top left) or keep the size. Paste as New Picture (Ctrl+Alt+V)
  makes the clipboard's image the picture, untitled (asking about unsaved changes first):
  it asks egui for the clipboard and takes the image that comes the next frame.
- **View**: zoom 5 %–6400 %, Ctrl+wheel around the pointer, Ctrl+plus/minus in steps, Ctrl+0
  actual size, Ctrl+B fit to window; a newly opened picture fits the window but isn't made
  bigger. The wheel scrolls (Shift+wheel sideways), the middle button drags the view.
  Pixels stay sharp when zoomed in; View > Pixel Grid shows them from 800 % up.
  Transparency shows as a checkerboard. Over the picture the pointer is a 1-point cross
  (15 points across), centred on a screen pixel so the lines are sharp, with a faint light
  halo for dark parts; the brush and eraser add a circle of their size; over a selection
  with the Select tool it's the Move pointer.
- **Image**: Crop to Selection (Ctrl+Shift+X), Resize (Ctrl+R; keeps proportions unless
  told not to, scaled with Catmull-Rom on premultiplied alpha so transparent edges stay
  clean), Canvas Size (Ctrl+Shift+R; where the picture goes in a 3×3 grid, new space
  transparent), Rotate (clockwise: 45° steps as buttons, or any whole degree 0–359, with a
  preview turned from a 160-pixel copy and the new size). Quarter turns move pixels
  exactly; other angles grow the canvas to fit, with transparent corners, sampled
  bilinearly on premultiplied alpha. One undo step. Flip Horizontal and Flip Vertical
  mirror the whole picture.
- **Status bar**: the pixel under the pointer, the selection's size, the picture's size and
  the zoom.
- **Settings** (gear): theme and the update check; the version label and in-app updates
  come from `mi_kit::update`, as in the other apps.

## Build and run

From the workspace root:

```sh
cargo run -p mi-painter -- picture.png      # debug
cargo build --release -p mi-painter         # -> target/release/mi-painter
cargo install --path mi-painter             # -> ~/.cargo/bin/mi-painter
```

`install.sh` writes a `.desktop` entry with PNG, JPEG and BMP MIME types and `%F`, so
mi-painter shows up under "Open with" for pictures. Releasing is covered in
[release.md](../../docs/release.md).

## Layout

| File | Role |
|---|---|
| `main.rs` | App shell: menus, toolbar and tool options, tool strip and colours, palette, status bar, shortcuts (`SHORTCUTS`, `KEYS` → `Command` → `App::run`), the dialogs (`Dialog`, `Answer`), unsaved-changes guard (`After`), file results |
| `canvas.rs` | `Canvas`: the picture as 1024-pixel textures with partial uploads, zoom and scrolling, checkerboard, grid, selection outline, brush circle; pointer → `Input` in picture pixels |
| `doc.rs` | `Doc`: the picture, history, selection and floating pixels; what each `Tool` does on press, drag and release |
| `draw.rs` | Drawing: `Stroke` (brush, eraser), `pencil`, `line`, `rectangle`, `ellipse` (coverage functions, smooth or hard edges), `flood` |
| `text.rs` | Text: the font, `lay_out` (letters, caret, box) and `draw` |
| `history.rs` | `Edit` (the pixels a change touched, by 64×64 tile), `Patch` (tiles or the whole picture), `History` (undo, redo, saved state, 512 MB budget) |
| `picture.rs` | `Picture` (RGBA, straight alpha), `Area`, `over` and `erase` blending, copy/paste, resize, canvas size, conversions for egui and `image` |
| `selection.rs` | `Selection`: bounds, mask and outline; rectangle, inverted, moved, cut out of a picture |
| `files.rs` | Background jobs (load, save, file dialogs) reporting through a channel; `encode` for PNG, JPEG and BMP |
| `settings.rs` | `Settings`: load, parse, save |

From mi-kit: `portal` (file dialogs, with the image filter), `wayland` (dropped files),
`launch`, `theme`, `config`, `fs`, `widgets`, `update`.

## Design notes

- **Pixels**: straight (not premultiplied) RGBA in a `Vec<[u8; 4]>`; egui gets premultiplied
  copies of the changed area only. Everything is drawn per pixel from coverage functions
  (distance to a segment, box overlap, an ellipse distance estimate), which gives smooth
  edges, hard edges (coverage ≥ 0.5) and the selection clip from the same code.
- **Undo by tiles**: an `Edit` copies each 64×64 tile the first time a change touches it;
  undo and redo swap those tiles with the picture. A dab on a big photo stores 16 KB, not
  the photo. Size changes store the whole picture. When the history passes 512 MB the
  oldest steps go.
- **Shapes and moves redraw from the original pixels** (`Edit::restore`, then draw again)
  each frame, so dragging never leaves traces and the result is one step.
- **Textures**: 1024-pixel tiles, so pictures of any size fit the GPU's texture limit;
  `set_partial` uploads only what changed. Nearest filtering when magnified (sharp pixels),
  linear when shrunk.
- **Saving while painting**: the save writes a copy of the picture and remembers how many
  steps it holds; steps made meanwhile stay unsaved.

## Development

Run the workspace checks from [AGENTS.md](../../AGENTS.md) after every change.

- `picture.rs`, `draw.rs`, `text.rs`, `history.rs` and `doc.rs` have unit tests on small
  pictures (blending, shapes as character grids, flood fill, text layout and clipping, undo
  of strokes, text, moves and crops).
- `main.rs` tests run the whole app headless: dragging with the mouse paints under the
  pointer at any zoom (both buttons), saving writes the file and clears ●, quitting asks,
  and a too-big paste grows the canvas; typing takes the tool keys until Esc.
- For visual checks, follow the self-screenshot recipe in mi-tasker's
  [docs](../../mi-tasker/docs/README.md#development).

## Known limitations

- One layer; no flipping a selection, no adjustments or effects yet (see TODO.md).
- Text: one font (no choice, no bold or italic, no fallback for letters it lacks, such as
  emoji); typing only at the end (no caret moving or selecting); once done it's pixels, not
  editable text.
- A resized or turned selection is resampled at each pointer move on the UI thread: smooth
  up to about a megapixel, slower beyond. Resizing changes width and height on their own
  (no keeping proportions).
- On X11 every new window opens where the last one closed, so windows opened together lie
  exactly on top of each other.
- Rotating a big picture by an angle that isn't a quarter turn takes a moment, on the UI
  thread.
- Selections are drawn as rectangles; other shapes come from adding, taking away and
  inverting (no magic wand or lasso yet).
- Some desktops use Alt+drag to move windows; there, taking away from a selection needs
  that setting changed.
- Pasted images that come with text on the clipboard (some browsers' "Copy image") paste
  as text, which mi-painter ignores.
- JPEG has no transparency (saved on white); BMP is saved with an alpha channel, which some
  old programs ignore.
- The whole picture is in memory twice while saving (a copy for the save thread).
