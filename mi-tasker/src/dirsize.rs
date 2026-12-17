//! Folder sizes, one level at a time: lists a folder's entries with each subfolder's total size.
//! Like `du -x`: allocated space, one filesystem only, symlinks not followed.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    /// Bytes allocated on disk, including everything below a folder.
    pub size: u64,
    /// Files inside (1 for a file).
    pub files: u64,
    /// A different filesystem mounted here; not scanned, like `du -x`.
    pub other_fs: bool,
    /// Last modified (unix seconds). For a folder, the newest change to anything inside it:
    /// its own timestamp only moves when an entry directly in it is added or removed.
    pub modified: u64,
}

pub struct Level {
    /// Biggest first.
    pub entries: Vec<Entry>,
    pub total: u64,
    /// Folders below this one that couldn't be read (usually permissions); their size is missing.
    pub unreadable: u64,
}

/// Shared with the UI while a scan runs.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
}

/// Scans `dir` one level deep, walking each subfolder on a pool of threads.
/// `Ok(None)` when cancelled; `Err` only when `dir` itself can't be read.
pub fn scan(dir: &Path, progress: &Progress) -> io::Result<Option<Level>> {
    let root_dev = fs::symlink_metadata(dir)?.dev();
    let mut entries = Vec::new();
    let mut work = Vec::new();
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        // DirEntry::metadata doesn't follow symlinks.
        let Ok(md) = item.metadata() else { continue };
        let other_fs = md.is_dir() && md.dev() != root_dev;
        if md.is_dir() && !other_fs {
            work.push((entries.len(), item.path()));
        }
        let size = allocated(&md);
        progress.bytes.fetch_add(size, Ordering::Relaxed);
        progress
            .files
            .fetch_add(u64::from(!md.is_dir()), Ordering::Relaxed);
        entries.push(Entry {
            name: item.file_name().to_string_lossy().into_owned(),
            path: item.path(),
            is_dir: md.is_dir(),
            size,
            files: u64::from(!md.is_dir()),
            other_fs,
            modified: modified(&md),
        });
    }

    let totals: Vec<Totals> = entries.iter().map(|_| Totals::default()).collect();
    let unreadable = AtomicU64::new(0);
    walk(work, root_dev, &totals, &unreadable, progress);
    if progress.cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }

    for (entry, t) in entries.iter_mut().zip(totals) {
        entry.size += t.size.into_inner();
        entry.files += t.files.into_inner();
        entry.modified = entry.modified.max(t.newest.into_inner());
    }
    biggest_first(&mut entries);
    Ok(Some(Level {
        total: entries.iter().map(|e| e.size).sum(),
        entries,
        unreadable: unreadable.into_inner(),
    }))
}

pub fn biggest_first(entries: &mut [Entry]) {
    entries.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
}

/// Deletes a file or folder permanently, like `rm -r --one-file-system`: a filesystem mounted
/// anywhere inside is left alone (and reported), so its contents are never touched.
/// Symlinks are removed, not followed. Stops at the first error; anything before it is gone.
pub fn delete(path: &Path) -> io::Result<()> {
    // The parent's device, so a mount point itself is refused too.
    let dev = fs::symlink_metadata(path.parent().unwrap_or(path))
        .map_err(at(path))?
        .dev();
    remove(path, dev)
}

fn remove(path: &Path, dev: u64) -> io::Result<()> {
    let md = fs::symlink_metadata(path).map_err(at(path))?;
    if !md.is_dir() {
        return fs::remove_file(path).map_err(at(path));
    }
    if md.dev() != dev {
        return Err(io::Error::other(format!(
            "{} is a separate filesystem mounted there, so it was left alone",
            path.display()
        )));
    }
    for item in fs::read_dir(path).map_err(at(path))? {
        remove(&item.map_err(at(path))?.path(), dev)?;
    }
    fs::remove_dir(path).map_err(at(path))
}

/// Names the path in an IO error, which otherwise only says e.g. "Permission denied".
fn at(path: &Path) -> impl Fn(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

fn modified(md: &fs::Metadata) -> u64 {
    md.mtime().max(0) as u64
}

/// What the walk adds up for one top-level entry.
#[derive(Default)]
struct Totals {
    size: AtomicU64,
    files: AtomicU64,
    newest: AtomicU64,
}

/// Space actually used, like `du` (sparse files count less, small files a whole block).
/// shortcut: hard-linked files are counted once per link; dedupe by inode if that matters.
fn allocated(md: &fs::Metadata) -> u64 {
    md.blocks() * 512
}

/// Work queue of (top-level entry index, folder); `busy` counts folders being read, so workers
/// know the walk is over when the queue is empty and nobody can add to it any more.
struct Queue {
    folders: Vec<(usize, PathBuf)>,
    busy: usize,
}

/// Walks every queued folder and everything below it, adding sizes to the entry it came from.
/// One thread per core (at most 16): the time goes into the kernel's directory and inode
/// lookups, which run in parallel well on SSDs.
fn walk(
    folders: Vec<(usize, PathBuf)>,
    root_dev: u64,
    totals: &[Totals],
    unreadable: &AtomicU64,
    progress: &Progress,
) {
    let queue = Mutex::new(Queue { folders, busy: 0 });
    let ready = Condvar::new();
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let next = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if let Some(folder) = q.folders.pop() {
                                q.busy += 1;
                                break Some(folder);
                            }
                            if q.busy == 0 {
                                break None;
                            }
                            q = ready.wait(q).unwrap();
                        }
                    };
                    let Some((index, dir)) = next else {
                        ready.notify_all();
                        return;
                    };
                    let mut found = Vec::new();
                    // Once cancelled, just drain the queue.
                    if !progress.cancel.load(Ordering::Relaxed) {
                        match fs::read_dir(&dir) {
                            Ok(items) => {
                                let t = &totals[index];
                                for item in items.flatten() {
                                    let Ok(md) = item.metadata() else { continue };
                                    let bytes = allocated(&md);
                                    t.size.fetch_add(bytes, Ordering::Relaxed);
                                    t.newest.fetch_max(modified(&md), Ordering::Relaxed);
                                    progress.bytes.fetch_add(bytes, Ordering::Relaxed);
                                    if md.is_dir() {
                                        if md.dev() == root_dev {
                                            found.push((index, item.path()));
                                        }
                                    } else {
                                        t.files.fetch_add(1, Ordering::Relaxed);
                                        progress.files.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                            Err(_) => {
                                unreadable.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    let mut q = queue.lock().unwrap();
                    q.folders.extend(found);
                    q.busy -= 1;
                    drop(q);
                    ready.notify_all();
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn sizes_folders_recursively_one_level_deep() {
        let root = std::env::temp_dir().join(format!("mi-tasker-dirsize-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let big = root.join("big/deeper/deepest");
        fs::create_dir_all(&big).unwrap();
        fs::create_dir_all(root.join("small")).unwrap();
        fs::create_dir_all(root.join("locked/inside")).unwrap();
        fs::write(big.join("a.bin"), vec![1u8; 300_000]).unwrap();
        // Deep inside and newer than anything else: becomes the top folder's date.
        let newest = std::time::UNIX_EPOCH + std::time::Duration::from_secs(4_000_000_000);
        fs::File::options()
            .write(true)
            .open(big.join("a.bin"))
            .unwrap()
            .set_modified(newest)
            .unwrap();
        fs::write(root.join("big/b.bin"), vec![1u8; 200_000]).unwrap();
        fs::write(root.join("small/c.bin"), vec![1u8; 10_000]).unwrap();
        fs::write(root.join("loose.bin"), vec![1u8; 50_000]).unwrap();
        // A symlink to the big folder must not count it twice.
        std::os::unix::fs::symlink(root.join("big"), root.join("link")).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();

        let level = scan(&root, &Progress::default()).unwrap().unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&root).unwrap();

        let names: Vec<&str> = level.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            &names[..3],
            ["big", "loose.bin", "small"],
            "biggest first: {names:?}"
        );
        let big = &level.entries[0];
        assert!(
            big.is_dir && big.size >= 500_000,
            "includes both nested files: {}",
            big.size
        );
        assert_eq!(big.files, 2);
        assert_eq!(
            big.modified, 4_000_000_000,
            "folder date is the newest file deep inside"
        );
        let loose = level
            .entries
            .iter()
            .find(|e| e.name == "loose.bin")
            .unwrap();
        assert!(loose.modified < 4_000_000_000, "a file keeps its own date");
        let link = level.entries.iter().find(|e| e.name == "link").unwrap();
        assert!(link.size < 10_000 && !link.is_dir, "symlink not followed");
        assert_eq!(
            level.unreadable, 1,
            "the locked folder is reported, not fatal"
        );
        assert_eq!(
            level.total,
            level.entries.iter().map(|e| e.size).sum::<u64>()
        );
    }

    #[test]
    fn delete_removes_the_tree_but_not_symlink_targets() {
        let root = std::env::temp_dir().join(format!("mi-tasker-delete-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("doomed/a/b")).unwrap();
        fs::create_dir_all(root.join("keep")).unwrap();
        fs::write(root.join("doomed/a/b/file"), b"x").unwrap();
        fs::write(root.join("doomed/top"), b"x").unwrap();
        fs::write(root.join("keep/precious"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("keep"), root.join("doomed/a/link")).unwrap();

        delete(&root.join("doomed")).unwrap();
        let gone = !root.join("doomed").exists();
        let kept = root.join("keep/precious").exists();
        let missing = delete(&root.join("doomed")).unwrap_err().to_string();
        fs::remove_dir_all(&root).unwrap();

        assert!(gone, "folder deleted");
        assert!(kept, "symlink target untouched");
        assert!(
            missing.contains("doomed"),
            "errors name the path: {missing}"
        );
    }

    #[test]
    fn delete_refuses_a_mount_point() {
        // /proc is its own filesystem; this must fail before touching anything.
        let err = delete(Path::new("/proc")).unwrap_err().to_string();
        assert!(err.contains("separate filesystem"), "{err}");
    }

    #[test]
    fn cancelled_scan_returns_nothing() {
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        assert!(scan(Path::new("/usr"), &progress).unwrap().is_none());
    }
}
