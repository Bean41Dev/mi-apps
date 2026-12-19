# mi-filer

Find any file on your disks by name, at once. mi-filer reads every folder you can open in a
second or two, then finds files as fast as you type.

## Features

- **Instant search**: type part of a name; every word must match, upper or lower case alike.
  A word with a `/` in it matches the path instead (`src/ main` finds `main` files in `src`
  folders). `*` and `?` are wildcards for the whole name: `*.txt`, `report-202?.pdf`.
  Results update with each key.
- **Results** with name, folder, size, date modified and owner; click a column to sort by it,
  again to reverse. Millions of results scroll smoothly.
- **Right-click** a result to open it, show it in your file manager, open a terminal in its
  folder or copy its path. Double-click or Enter opens it; the arrow keys move through the
  results.
- **Scans in the background**: each start shows the last scan's results at once while a new
  scan runs; Rescan reads the disks again whenever you like.
- **Exclusions**: leave out folders by name (like `node_modules`, `target`, `.git` and
  `.cache`, left out by default) or by path. System views like `/proc`, network shares and
  app images are always left out.
- **A key to open it**: bind a shortcut to `mi-filer` in your desktop's keyboard settings;
  pressing it again brings the open window to the front.
- **Settings**: light, dark or system theme.

## Install

On x86_64 Linux, this installs (or updates to) the latest release in `~/.local/bin` and adds
it to your app menu:

```sh
curl -fsSL https://raw.githubusercontent.com/Bean41Dev/mi-apps/main/mi-filer/install.sh | sh
```

To uninstall, delete `~/.local/bin/mi-filer` and
`~/.local/share/applications/mi-filer.desktop` (and `~/.config/mi-filer` for the settings,
`~/.cache/mi-filer` for the saved index).

### From source

You need a [Rust toolchain](https://rustup.rs). Then, from the root of the
[mi-apps](https://github.com/Bean41Dev/mi-apps) repository:

```sh
cargo install --path mi-filer
mi-filer
```

Settings are saved to `~/.config/mi-filer/settings`, the index to `~/.cache/mi-filer/index`.

## More

The [detailed notes](docs/README.md) cover how it works, the code layout, design decisions
and known limitations; [TODO.md](docs/TODO.md) has what's planned next and the
[changelog](docs/CHANGELOG.md) what changed in each version.

## License

Licensed under either of [Apache License, Version 2.0](../LICENSE-APACHE) or
[MIT license](../LICENSE-MIT) at your option.
