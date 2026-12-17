# mi-tasker: detailed notes

How mi-tasker works, how it's laid out, and how to work on it. For a short overview see the
[project README](../README.md).

mi-tasker is written in Rust with [egui](https://github.com/emilk/egui) (eframe 0.38). It was built
and tested on CachyOS / KDE Plasma (Wayland) with a Ryzen 9 5950X, an RTX 4080 (proprietary
driver) and an NVMe disk with LUKS.

## Features

The window has five tabs. The gear icon (top right) opens Settings; the version (from
`Cargo.toml`) is shown faintly next to it. At start (unless turned off in Settings) mi-tasker
checks GitHub for a newer release; when there is one the version turns into a link with ↑ in
front. Clicking the version opens the Updates window: release notes link, Check now, **Update
to x.y.z** (downloads the release, checks its `.sha256` and replaces the binary atomically)
and then **Restart now**.

- **Usage**: a sidebar of devices and a detail page for the selected one. Graphs keep 60 samples.
  - **CPU**: overall utilization, or one graph per logical processor.
  - **Memory**: usage, a composition bar (in use, cache, free), and committed memory (the limit is shown only when overcommit is enforced).
  - **Disks**: one entry per physical disk, showing read/write activity, response time, and space used on its mounts. Disks behind LUKS/LVM are resolved through their dm slaves.
  - **Network**: one entry per physical interface plus the default-route interface, showing traffic, IPv4/IPv6 addresses, link speed and Wi-Fi signal.
  - **GPUs**: NVIDIA through NVML; other vendors through sysfs. Shows utilization, with memory and temperature charts side by side.
- **Processes**:
  - Processes grouped by name, expandable, with sortable columns and search (the search covers the command line too).
  - Memory is PSS for your own processes and RSS for other users' processes. PSS is expensive to read, so each process is re-read only every 10 refreshes.
  - End task / Force kill.
  - Right-click menu: Open in file explorer / Open in terminal.
  - A details pane at the bottom.
- **Startup**:
  - XDG autostart apps plus enabled systemd services (user and system), with on/off toggles.
  - Turning an app off writes an override with `Hidden=true` to `~/.config/autostart`.
  - Services are toggled over D-Bus. System services may ask for your password through polkit.
- **Services**: every systemd service, with Start/Stop/Restart and filters (All / Running / Failed / Stopped).
- **Disk space**: pick a mounted filesystem and Scan. The scan lists one folder level, biggest first; each folder's size includes everything below it.
  - **Columns:** Name, Size, Share, Files, Modified. A folder's Modified date is the newest change anywhere inside it.
  - **Drilling in:** click a folder to scan that level. Up and the breadcrumb path go back. Results are cached for the session; Rescan refreshes the current folder.
  - **Measuring:** sizes are space used on disk (like `du`). The scan stays on one filesystem (like `du -x`) and doesn't follow symlinks. It runs on up to 16 threads and can be cancelled.
  - **Right-click menu:** Open in file explorer / Open in terminal / **Delete…**.
    - Delete asks for confirmation and is permanent (no Trash).
    - It never crosses into another filesystem mounted inside the folder (like `rm -r --one-file-system`).
    - After a delete, the cached sizes of the folders above are updated without a rescan.
- **Settings** (gear icon):
  - **Theme:** System / Light / Dark. "System" follows the desktop live through the XDG portal.
  - **Refresh interval:** 0.5 / 1 / 2 / 5 s.
  - **Updates:** check for update on start (on by default).
  - Saved to `$XDG_CONFIG_HOME/mi-tasker/settings` (normally `~/.config/mi-tasker/settings`) as `theme=…`, `refresh_ms=…` and `check_updates=…` lines.

## Build and run

mi-tasker is part of the [mi-apps](../../README.md) workspace. From the workspace root:

```sh
cargo run -p mi-tasker                 # debug
cargo build --release -p mi-tasker     # -> target/release/mi-tasker
cargo install --path mi-tasker         # -> ~/.cargo/bin/mi-tasker
```

Publishing a release for `install.sh` is covered in [release.md](../../docs/release.md).

**Runtime requirements:** Linux with `/proc` and `/sys`, systemd, and a D-Bus session.

**Optional:**
- the XDG desktop portal, to follow the system theme
- `libnvidia-ml.so`, loaded at runtime, for NVIDIA GPU stats
- `pci.ids` (from hwdata), for GPU names

The release profile strips symbols to keep the download small. The workspace `Cargo.toml` trims debug info in the dev profile (`line-tables-only` for mi-tasker, none for dependencies). This cut the debug binary from about 490 MB to 130 MB. Cargo never deletes superseded builds, so run `cargo clean` now and then.

## Layout

| File | Role |
|---|---|
| `main.rs` | App shell: tabs, Settings modal contents |
| `settings.rs` | `Settings` (refresh atomic + `Arc<Theme>`, shared via `Arc`), parse and save, `history_span` |
| `sampler.rs` | One background thread that samples everything each interval into `Arc<Mutex<Stats>>`; `HISTORY = 60` |
| `cpu.rs`, `memory.rs`, `disk.rs`, `net.rs`, `gpu.rs` | Readers for each resource, plus their histories |
| `procs.rs` | Per-process scan (CPU, PSS/RSS, disk I/O, cmdline), `details(pid)`, `exe_path(pid)` |
| `usage.rs` | Usage tab: sidebar and detail pages, graph painting, `format_bytes`, colour palette (`tone`) |
| `processes.rs` | Processes tab; also holds `local_time` (used by Disk space) |
| `startup.rs`, `services.rs`, `systemd.rs` | Startup and Services tabs; systemd D-Bus calls (`services`, `set_enabled`, `control`) |
| `dirsize.rs` | Parallel one-level folder scanner, `delete` that stays on one filesystem |
| `diskspace.rs` | Disk space tab: mount picker, scan jobs, cache, breadcrumb, table, delete confirmation |
| `launch.rs` | Opens the file manager (FileManager1 `ShowItems`, else `xdg-open`) and a terminal (`$TERMINAL`, then kdeglobals `TerminalApplication`, then a list of known terminals) |
| `table.rs` | Sortable table headers shared by the tabs |

## Design notes

- **Never block the UI.**
  - All file and D-Bus I/O runs on background threads. The UI only reads the latest results.
  - Locks: draw while holding the lock, then act (D-Bus calls, spawning jobs) after releasing it, to avoid deadlocks.
  - Finished work is passed back through `Arc<Mutex<Option<T>>>` (the `Done<T>` type in `diskspace.rs`) and picked up on the next frame.
- **Cost control:**
  - Per-process PSS is read only while the Processes tab is visible, and spread across refreshes by pid.
  - Detail panes re-read at most once a second, not on every frame.
- **Refresh interval:** graphs always keep 60 samples, so their time span follows the interval (30 s to 5 min). A new interval takes effect after the current wait.
- **No new dependencies for small things:** settings are a plain key=value file and dates are formatted with `libc::localtime_r`. The gear icon is from the [Phosphor](https://phosphoricons.com) icon font (through `mi-kit`), which mi-noter's toolbar uses too.
- **Shared with other apps (`mi-kit`):** theme choice and the portal theme watcher (`theme`), the settings file path, load and save (`config`, saved with `fs::write_atomic`), the gear button and Settings modal frame (`widgets`), the update check and version label (`update`).
- **egui 0.38:** see the API notes in the workspace [AGENTS.md](../../AGENTS.md).
- **Interaction:** `selectable_labels` is off globally so whole table rows are clickable.

## Development

After every change, run the workspace checks from [AGENTS.md](../../AGENTS.md) (mi-tasker has
37 tests; mi-kit's own tests cover the theme and settings file code).

**Visual checks:**
1. Temporarily make the app open on the screen you want to see, e.g. change `#[default]` on `Tab`, or set `selected: Resource::Gpu(0)` in `usage.rs`.
2. Let mi-tasker capture its own window with `ctx.send_viewport_cmd(ViewportCommand::Screenshot(..))`, write the image out as PPM, then exit. This works even when another window is in front, unlike `spectacle -a`.
3. Restore the source and delete the image.

Tests that touch disk use folders under `/tmp` and remove them. Never let a test call `Settings::set_*`, because those save to the real config file.

## Known limitations

These are marked `shortcut:` in the code:
- Disk space counts a hard-linked file once per link.
- GPUs are detected once at startup; hotplugging an eGPU needs a restart.
- Network shows virtual interfaces (VPN, bridges) only when they carry the default route.
- Terminal command settings are split on whitespace, so quoted arguments don't work.
- Process user names come from `/etc/passwd`, so LDAP/sssd users show as numeric uids.

**Not implemented:**
- A "Paused" refresh option
- Sorting Disk space by Modified
- Deleting to the Trash
- Scanning as root (root-owned folders are counted as unreadable)
- Expiring the Disk space cache automatically (use Rescan)
- LTO in the release profile
- Builds for architectures other than x86_64
