# mi-filer TODO

## First version (done)

- [x] Parallel scan of everything the user can read, with exclusions and skipped mounts.
- [x] Index saved to disk, shown at start while a new scan runs.
- [x] Search as you type (words, paths with `/`), sortable results table.
- [x] Open, show in file manager, open terminal, copy path; keys; one window for the hotkey.

## Later

- [ ] Scan as root (optional, through `pkexec`), for folders the user can't read.
- [x] Wildcards (`*.rs`, `?`).
- [ ] Whole-word or exact-case matching.
- [ ] Folder sizes.
- [ ] Choosing which disks to scan.
