# Releasing

Releases are built and published from your machine; there's no CI and no package registry.
Each app is released on its own: a fix in one app releases only that app. Changes to
`mi-kit` ride along with each app's next release.

Users install with the app's `install.sh` (e.g. [`mi-tasker/install.sh`](../mi-tasker/install.sh)),
which downloads the app's newest release from GitHub into `~/.local/bin` and writes an app
menu entry, `~/.local/share/applications/<app>.desktop`, whose name matches the window's app id.

## Requirements

- Docker (the daemon running, and your user allowed to use it)
- [`gh`](https://cli.github.com), logged in with push access to `Bean41Dev/mi-apps`
- [`cargo-about`](https://github.com/EmbarkStudios/cargo-about):
  `cargo install cargo-about --locked --features cli`

## Steps

1. Bump `version` in `<app>/Cargo.toml`, run `cargo build` so `Cargo.lock` follows, rename
   `## Unreleased` in `<app>/docs/CHANGELOG.md` to `## <version> (<date>)` (and start a new
   empty `## Unreleased` above it), and commit.
2. Push `main`.
3. Run `./release.sh <app>`, e.g. `./release.sh mi-tasker`. It:
   - refuses to run with uncommitted changes, when the tag `<app>-v<version>` already exists,
     or when the changelog has no `## <version>` section with notes;
   - builds `cargo build --release --locked -p <app>` in a `rust:1-bookworm` container;
   - packs the binary, licenses, the app's README and `THIRD-PARTY.md` into
     `target/dist/<app>/<app>-x86_64-linux.tar.gz` plus a `.sha256` file, and prints the glibc
     version the binary needs;
   - asks before it creates and pushes the tag and publishes the GitHub release with both
     files. The release notes are that changelog section.

Answer "n" at the prompt to only build, e.g. to try `target/dist/<app>/<app>` first.

Never publish a pre-release: `install.sh` would pick it up (see below).

## Third-party notices

The binary bundles a few hundred crates, egui's fonts and the Phosphor icon font; their
licences (all permissive) ask that their notices go along with it. `cargo about` writes
`THIRD-PARTY.md` for the app from the crates in its build: `about.toml` lists the licences
it may use, in order of preference, and `about.hbs` is the template, which also holds the
Phosphor Icons licence (the font's own, not egui-phosphor's). A new dependency under a
licence not in `about.toml` stops the release with an error: check the licence, then add it.

## Why Docker

A binary links against the glibc of the system it was built on, and refuses to start on a
system with an older one. A rolling-release host would produce a binary that only runs on
equally new distros. Building on Debian 12 (glibc 2.36) keeps it running on Ubuntu 22.04+,
Debian 12+, Fedora and Arch. Everything else (Wayland/X11, Vulkan/GL, NVML) is loaded at
runtime, so the same binary works with or without an NVIDIA GPU.

The container uses `target/docker` for its build and crate cache, so it doesn't disturb the
normal `target/` builds.

## Contract with install.sh and the in-app updater

GitHub's `releases/latest` is per repository, so it may point to another app. `install.sh`
instead lists `https://api.github.com/repos/Bean41Dev/mi-apps/releases` (the first 100,
drafts hidden, pre-releases not) and takes the highest version among the tags named
`<app>-v*`. The API sorts by tag name, not by date or version (`v0.9.0` comes before
`v0.10.0`), so `install.sh` and the in-app updater compare the versions themselves.
Unauthenticated, the list can lag about a minute behind a new release. It then downloads
`<app>-x86_64-linux.tar.gz` and its `.sha256` from that release, so every release
must attach both under exactly those names, and the tarball must hold the binary as `<app>`
at its top level. The apps' own updater (`mi_kit::update`) finds and downloads releases the
same way.
