# mi-filer: detailed notes

How mi-filer works, how it's laid out, and how to work on it. For a short overview see the
[project README](../README.md); for what's planned, [TODO.md](TODO.md).

mi-filer is written in Rust with [egui](https://github.com/emilk/egui) (eframe 0.38), with
the same stack and conventions as the other mi-apps. The aim: Everything-style file name
search, without a service running all the time: scan when the window opens (a second or two),
search in milliseconds.

## Features

- **Scan**: everything under `/` the user may read, by a pool of threads (as many as there
  are cores, at most 16). Each entry's size, date modified and owner come from one `statx`
  relative to the open folder; symbolic links are listed, never followed. Folders that can't
  be read are counted (shown in the status bar) and skipped.
  - Left out: the exclusions, and mounts with nothing worth finding, read from
    `/proc/self/mounts`: kernel views (`proc`, `sysfs`, `cgroup`…), network shares (NFS,
    CIFS…), FUSE filesystems except `fuseblk` (NTFS and exFAT drives), app images
    (`squashfs`) and container layers (`overlay`). `tmpfs` stays, so drives under
    `/run/media` are found.
  - On this kind of machine: 1.29 M files and folders in 1.2 s with a warm disk cache
    (2.2 M in 2.1 s without the default exclusions). A cold cache after boot is slower.
- **Index**: kept on disk in `$XDG_CACHE_HOME/mi-filer/index` (71 MB for 1.29 M entries; a
  header, then each column as little-endian arrays, checked fully on load). At start the
  saved index shows at once (about 30 ms to load) while a new scan runs; the new one then
  replaces it and is saved.
- **Search**: each word must be in the name, ignoring case (ASCII without allocating, other
  letters by lowercasing the name); a word with `/` must be in the full path. A word with
  `*` or `?` is a wildcard that must match the whole name (or path), backtracking only to
  the last `*`. Runs on all cores over the whole index each time: 4–7 ms for a million
  entries. Results come in name order; sorting by another column takes up to about 100 ms
  for a million results. Each search runs on a thread of its own; an answer to an older
  query is dropped.
- **Results** (`egui_extras` table, only the visible rows drawn): icon and name, folder,
  size (files), date modified (`mi_kit::format::local_time`), owner (from `/etc/passwd`).
  Click a header to sort, again to reverse; ties keep name order.
- **Actions** (right-click; double-click and Enter open): Open (`xdg-open`), Show in File
  Manager (FileManager1 `ShowItems`, selecting it), Open Terminal Here (the folder itself
  for a folder), Copy Path. A file gone since the scan says so instead.
- **Keys**: the search field keeps the keyboard (typing always goes there, whatever was
  clicked); Up and Down move the selection, Enter opens it (or the first result).
- **Exclusions** (button): tags with ×, a field to add. A plain name leaves out every
  folder with that name; `/path` or `~/path` leaves out that folder. Defaults:
  `node_modules`, `target`, `.git`, `.cache`, `/.snapshots`. Saved as `exclude=` lines in the
  settings; applied at the next scan.
- **One window**: a later launch (the hotkey) hands over to the running mi-filer through
  `mi_kit::instance`, which comes to the front (`mi_kit::wayland` activation on Wayland).
- **Settings** (gear): theme and the update check; the version label and in-app updates
  come from `mi_kit::update`, as in the other apps. The window remembers its size.

## Build and run

From the workspace root:

```sh
cargo run -p mi-filer                       # debug (the scan is slower unoptimized)
cargo build --release -p mi-filer           # -> target/release/mi-filer
cargo install --path mi-filer               # -> ~/.cargo/bin/mi-filer
```

Releasing is covered in [release.md](../../docs/release.md).

## Layout

| File | Role |
|---|---|
| `main.rs` | App shell: search bar, results table, status bar, keys, actions, exclusions and settings windows, background messages (`Done`) |
| `index.rs` | `Raw` (entries as found) → `Index` (columns sorted by name, path ranks); `search`, `sort`, `save`, `load` |
| `scan.rs` | The parallel folder walk, `Exclusions`, the mounts to skip, `Progress` |
| `settings.rs` | `Settings`: theme, update check, exclusions; load, parse, save |

From mi-kit: `instance` (one window), `wayland` (coming to the front), `launch` (open, file
manager, terminal, background start), `format` (sizes, times, user names), `window`,
`theme`, `config`, `widgets`, `update`.

## Design notes

- **Columns, in name order**: names in one byte array with offsets, and one vector per field
  (parent, size, mtime, uid, kind, path rank): about 58 bytes an entry, no pointers. Ids are
  positions in name order, so a search walking the ids in order yields name-sorted results,
  and a folder's children (listed by id) are already sorted.
- **Path order without strings**: folders are numbered depth first with each one's
  subfolders by name; an entry's path rank is its place by (its folder's number, its id),
  counted out in one pass. Sorting by Path is then a sort by one number.
- **The scan** shares one lock: a thread takes a folder, reads it without the lock, then
  adds its entries (getting their ids) and queues its subfolders. Afterwards glibc is asked
  to return the threads' scratch memory (`malloc_trim`), which otherwise stayed with the
  process (183 MB instead of the index's ~75).
- **No live updates**: results are as of the last scan, kept simple on purpose; a scan is
  cheap enough to run at each start.

## Development

Run the workspace checks from [AGENTS.md](../../AGENTS.md) after every change.

- `index.rs` tests search (case, non-ASCII, paths), sorting by each column and saving,
  loading and refusing damaged files; `scan.rs` scans a temporary tree (exclusions,
  symbolic links) and parses mounts; `main.rs` runs a scan, searches and sorts through the
  app, and checks the next start gets the saved index first.
- Tests scan only temporary folders and never touch `~/.cache/mi-filer`.
- For visual checks, follow the self-screenshot recipe in mi-tasker's
  [docs](../../mi-tasker/docs/README.md#development), with `XDG_CACHE_HOME` pointing at a
  temporary folder so the index isn't written to the real cache.

## Known limitations

- Results are as of the last scan: files made since don't show until a rescan, and files
  deleted since still do (opening one says it's gone).
- Folders the user can't read aren't searched (no scan as root yet).
- A name exclusion leaves out every folder with that name, also ones you'd want (`target`
  in a photo collection, say).
- Network shares and other FUSE filesystems are never scanned.
- Owners are named from `/etc/passwd`; users from LDAP or sssd show as numbers.
- Sizes are of files only; folders show none.
- With more than a few million results, rows near the end of the list can sit a pixel off:
  the table's height outgrows the precision of the numbers egui positions rows with.
