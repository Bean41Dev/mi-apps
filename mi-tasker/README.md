# mi-tasker

A fast, native task manager for Linux. See what your machine is doing, manage processes,
startup apps and services, and find what's filling up your disk, all in one window.

## Features

- **Usage**: live graphs for CPU (overall or per core), memory, each disk, each network
  connection and each GPU (NVIDIA, AMD, Intel), including GPU memory and temperature.
- **Processes**: processes grouped by app, sortable and searchable, with accurate memory use.
  End or force-kill a task, open its folder, or open a terminal where it lives.
- **Startup**: turn autostart apps and startup services on or off.
- **Services**: start, stop and restart systemd services, and spot failed ones at a glance.
- **Disk space**: scan a disk to see which folders and files take the most space, drill into
  them, and delete what you don't need (with confirmation, and never touching other mounted
  drives).
- **Settings**: light, dark or system theme, and a refresh interval from 0.5 to 5 seconds.

## Requirements

- Linux with systemd
- For NVIDIA GPU stats: the proprietary NVIDIA driver
- Optional: an XDG desktop portal (KDE, GNOME…) so the theme follows your desktop

## Install

On x86_64 Linux, this installs (or updates to) the latest release in `~/.local/bin` and adds
it to your app menu:

```sh
curl -fsSL https://raw.githubusercontent.com/Bean41Dev/mi-apps/main/mi-tasker/install.sh | sh
```

To uninstall, delete `~/.local/bin/mi-tasker` and `~/.local/share/applications/mi-tasker.desktop`
(and `~/.config/mi-tasker` for the settings).

### From source

You need a [Rust toolchain](https://rustup.rs). Then, from the root of the
[mi-apps](https://github.com/Bean41Dev/mi-apps) repository:

```sh
cargo install --path mi-tasker
mi-tasker
```

Or build it without installing:

```sh
cargo build --release -p mi-tasker
./target/release/mi-tasker
```

Settings are saved to `~/.config/mi-tasker/settings`.

## More

The [detailed notes](docs/README.md) cover how each feature works, the code layout, design
decisions, development checks and known limitations. What changed in each version is in the
[changelog](docs/CHANGELOG.md).

## License

Licensed under either of [Apache License, Version 2.0](../LICENSE-APACHE) or
[MIT license](../LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in this project, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
