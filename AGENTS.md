# Notes for coding assistants

mi-apps is a family of native Linux apps that feel nice, in Rust with egui (eframe 0.38).
Before working on an app, read its `docs/README.md`: features, code layout, design rules,
checks and known limitations.

## Workspace

- One Cargo workspace, one `Cargo.lock`, so every app uses the same egui. Shared dependency
  versions go in `[workspace.dependencies]`; build profiles live only in the root `Cargo.toml`.
- Each app stays standalone: own name, binary, version, README, `docs/`, `install.sh`,
  `.desktop` entry and `~/.config/<app>`. `cargo install --path <app>` builds only that app.
- `mi-kit` holds shared code, but code moves in only when a second app needs it (rule of
  two). App-specific code stays in the app. Its modules:
  - `theme`: System / Light / Dark choice; `follow_system` tracks the desktop via the XDG portal;
    `small_corners` (both apps call it at start) undoes egui 0.38's rounder widgets, and
    `solid_scroll_bars` keeps scroll bars at full size instead of egui's floating ones.
  - `config`: `~/.config/<app>/settings` path, load, save, and `key=value` parsing;
    `state_path` for `~/.local/state/<app>/…`.
  - `recent`: the Open Recent list (`~/.local/state/<app>/recent`) and `menu_path`.
  - `window`: the window's size, place and maximized state, saved on exit and given to the
    window at the next start.
  - `fs`: `write_atomic`, a crash-safe file save that keeps symlinks, hard links and modes.
  - `portal`: file dialogs through the XDG desktop portal (Open with file-type filters,
    Save, pick a folder), from a background thread.
  - `wayland`: what winit doesn't do on Wayland: files dropped on the window, and coming to
    the front with an activation token.
  - `launch`: `run_in_background`, so a start from a terminal frees the terminal at once;
    opening a file, the file manager (with the file selected) and a terminal.
  - `instance`: one window for all launches, over a socket in `$XDG_RUNTIME_DIR`.
  - `format`: sizes, local times and user names, shown the same way everywhere.
  - `widgets`: the gear button and the Settings modal frame.
  - `update`: check for a newer release, the version label and Updates window, and
    installing an update over the running binary (then restarting on exit).
- Releases are per app: tags `<app>-v<version>`, built and published with
  `./release.sh <app>`. See [docs/release.md](docs/release.md).

## egui 0.38 API notes

- `App::ui(&mut self, ui, frame)`
- `egui::Panel::top/left/bottom(..).show(ui, ..)`
- `Id::new` is deprecated: use `Id::unique` for global ids
- `ColorImage::pixels()` is a method

## Working on a real desktop

- Never edit system files. Never trigger polkit password prompts (e.g. by toggling or
  starting system services while testing); user services are fine.
- Clean up after testing: close any app windows you started, delete screenshots, temp files
  and test units.
- You can't click in the UI. For visual checks, temporarily change the defaults so the app opens
  on the screen you need, let the app capture its own window (`ViewportCommand::Screenshot`,
  see mi-tasker's docs), then restore the source. Desktop screenshot tools capture whatever
  window is in front, which may be the user's.
- Tests must never write the user's real config files, or reach the network.

## Git and GitHub

Commit locally as you go, but ask the user before every `git push`, tag push, or change on
GitHub (releases, release notes, settings).

## After every change

From the workspace root:

```sh
cargo build && cargo fmt && cargo fmt --check && cargo clippy -q && cargo test -q
```

No warnings, no clippy findings, all tests passing. Update the app's `docs/README.md` when
features, layout or design rules change, and keep each README short and user-facing. Add
user-visible changes (in user terms) under `## Unreleased` in the app's `docs/CHANGELOG.md`;
changes to `mi-kit` go in the changelog of each app they affect.
