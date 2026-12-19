# Changelog

User-visible changes to mi-tasker. Versions are tagged `mi-tasker-v<version>`.

## Unreleased

### Changed

- Sizes under 1 KB show in bytes (512 B rather than 0 KB).

## 0.2.4 (2026-12-19)

### Fixed

- No longer freezes at start (for up to 25 s, or until killed) when the desktop's portal
  service is stuck, as GNOME's sometimes is: the window opens and picks up the light or dark
  theme once the portal answers.

## 0.2.3 (2026-12-18)

### Changed

- Scroll bars keep their full size instead of staying thin until you point at them.

## 0.2.2 (2026-12-17)

### Changed

- Menus and dialogs have small corners, like the buttons, instead of round ones.
- The settings gear is from the Phosphor icon set, matching mi-noter's toolbar.
- Release downloads include `THIRD-PARTY.md`, the licences of the bundled components.

## 0.2.1 (2026-12-17)

### Changed

- Text fields, buttons and tabs have small corners again instead of pill shapes.

## 0.2.0 (2026-12-17)

### Added

- Updates from inside the app: an ↑ before the version (top right) when a newer release is
  out; clicking the version shows the release notes link and updates mi-tasker in place, then
  restarts it.
- Settings: "Check for update on start" (on by default).

### Fixed

- An empty or relative `XDG_CONFIG_HOME` no longer makes mi-tasker save its settings in the
  current folder; it uses `~/.config/mi-tasker` instead.
- Settings are flushed to disk before they replace the old file, so a crash can't leave an
  empty settings file.

## 0.1.0 (2026-12-17)

First release.

- **Usage**: live graphs for CPU (overall or per core), memory, disks, network connections
  and GPUs (NVIDIA, AMD, Intel), including GPU memory and temperature.
- **Processes**: grouped by app, sortable and searchable, with accurate memory use; end or
  force-kill, open the folder or a terminal there.
- **Startup**: turn autostart apps and startup services on or off.
- **Services**: start, stop and restart systemd services; failed ones stand out.
- **Disk space**: scan a disk, drill into folders, delete what you don't need.
- **Settings**: light, dark or system theme; refresh interval from 0.5 to 5 seconds.
