//! The scan: every folder under the root read by a pool of threads, each entry with its size,
//! date and owner (one `statx` each, relative to the open folder). Folders the user can't
//! read are counted and skipped; excluded ones, and mounts with nothing worth finding
//! (`/proc`, network shares, app images), are left out entirely.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::index::{DIR, FILE, Index, LINK, NONE, OTHER, Raw};

/// Read by the window while a scan runs.
#[derive(Default)]
pub struct Progress {
    pub found: AtomicUsize,
    pub unreadable: AtomicUsize,
}

/// What a scan leaves out.
#[derive(Default)]
pub struct Exclusions {
    /// Folders with these names, anywhere.
    pub names: HashSet<Vec<u8>>,
    /// These folders.
    pub paths: HashSet<PathBuf>,
}

impl Exclusions {
    /// From the user's list: `/path` (or `~/path`) is that folder, anything else a name.
    pub fn new(list: &[String], home: Option<&Path>) -> Self {
        let mut out = Self::default();
        for item in list.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            match (item.strip_prefix("~/"), home) {
                (Some(rest), Some(home)) => out.paths.insert(home.join(rest.trim_end_matches('/'))),
                _ if item.starts_with('/') => {
                    let path = item.trim_end_matches('/');
                    out.paths
                        .insert(PathBuf::from(if path.is_empty() { "/" } else { path }))
                }
                _ => out.names.insert(item.as_bytes().to_vec()),
            };
        }
        out
    }
}

/// Mount points in `/proc/self/mounts` (as `mounts`) whose files aren't worth finding:
/// kernel views (`/proc`, `/sys`), network and FUSE shares (slow, and not the user's disks),
/// app images and container layers (copies of other files).
pub fn skipped_mounts(mounts: &str) -> Vec<PathBuf> {
    const SKIP: &[&str] = &[
        "proc",
        "sysfs",
        "devtmpfs",
        "devpts",
        "securityfs",
        "cgroup",
        "cgroup2",
        "pstore",
        "efivarfs",
        "bpf",
        "debugfs",
        "tracefs",
        "mqueue",
        "hugetlbfs",
        "configfs",
        "fusectl",
        "binfmt_misc",
        "autofs",
        "rpc_pipefs",
        "nsfs",
        "selinuxfs",
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "smbfs",
        "9p",
        "ceph",
        "glusterfs",
        "davfs",
        "squashfs",
        "overlay",
    ];
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (point, fs) = (fields.nth(1)?, fields.next()?);
            let skip = SKIP.contains(&fs) || (fs.starts_with("fuse.") && fs != "fuseblk");
            skip.then(|| PathBuf::from(OsStr::from_bytes(&unescape(point))))
        })
        .collect()
}

/// `\040`-style octal escapes, as the kernel writes spaces and such in mount points.
fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| b[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match octal {
            Some(d) => {
                out.push(d.iter().fold(0u8, |n, c| n.wrapping_mul(8) + (c - b'0')));
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

/// Scans `root` with `threads` threads; nothing is followed through symbolic links.
pub fn scan(root: &Path, skip: &Exclusions, progress: &Progress, threads: usize) -> Index {
    struct State {
        raw: Raw,
        /// Folders still to read: their id and path.
        jobs: Vec<(u32, PathBuf)>,
        /// Threads reading a folder now.
        busy: usize,
    }
    let mut raw = Raw::default();
    let md = fs::symlink_metadata(root).ok();
    let id = raw.push(
        root.as_os_str().as_bytes(),
        NONE,
        DIR,
        0,
        md.as_ref().map_or(0, |m| m.mtime()),
        md.as_ref().map_or(0, |m| m.uid()),
    );
    let state = Mutex::new(State {
        raw,
        jobs: vec![(id, root.to_path_buf())],
        busy: 0,
    });
    let wake = Condvar::new();
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                let mut found = Vec::new();
                loop {
                    let (dir, path) = {
                        let mut st = state.lock().unwrap();
                        loop {
                            if let Some(job) = st.jobs.pop() {
                                st.busy += 1;
                                break job;
                            }
                            if st.busy == 0 {
                                return;
                            }
                            st = wake.wait(st).unwrap();
                        }
                    };
                    found.clear();
                    match fs::read_dir(&path) {
                        Ok(entries) => {
                            for entry in entries.flatten() {
                                let Ok(md) = entry.metadata() else { continue };
                                let t = md.file_type();
                                let kind = match () {
                                    _ if t.is_dir() => DIR,
                                    _ if t.is_file() => FILE,
                                    _ if t.is_symlink() => LINK,
                                    _ => OTHER,
                                };
                                let name = entry.file_name();
                                let sub = (kind == DIR).then(|| path.join(&name));
                                if sub.as_ref().is_some_and(|sub| {
                                    skip.names.contains(name.as_bytes()) || skip.paths.contains(sub)
                                }) {
                                    continue;
                                }
                                found.push((name, kind, md.len(), md.mtime(), md.uid(), sub));
                            }
                        }
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                            progress.unreadable.fetch_add(1, Relaxed);
                        }
                        Err(_) => {}
                    }
                    progress.found.fetch_add(found.len(), Relaxed);
                    let mut st = state.lock().unwrap();
                    for (name, kind, size, mtime, uid, sub) in found.drain(..) {
                        let id = st.raw.push(name.as_bytes(), dir, kind, size, mtime, uid);
                        if let Some(sub) = sub {
                            st.jobs.push((id, sub));
                        }
                    }
                    st.busy -= 1;
                    drop(st);
                    wake.notify_all();
                }
            });
        }
    });
    let scanned = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    state.into_inner().unwrap().raw.finish(scanned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_finds_everything_but_exclusions_and_never_follows_links() {
        let root = std::env::temp_dir().join(format!("mi-filer-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["a/deep/er", "a/node_modules/pkg", "b", "skip/me"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("a/deep/er/file.txt"), "12345").unwrap();
        fs::write(root.join("a/node_modules/pkg/index.js"), "").unwrap();
        fs::write(root.join("b/other.txt"), "").unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("b/link")).unwrap();
        let list = ["node_modules".into(), format!("{}/skip/", root.display())];
        let skip = Exclusions::new(&list, None);
        let progress = Progress::default();
        let ix = scan(&root, &skip, &progress, 3);

        let mut paths: Vec<_> = ix.search("").iter().map(|&i| ix.path(i)).collect();
        paths.sort();
        let expect: Vec<_> = [
            "a",
            "a/deep",
            "a/deep/er",
            "a/deep/er/file.txt",
            "b",
            "b/link",
            "b/other.txt",
        ]
        .iter()
        .map(|p| root.join(p))
        .collect();
        assert_eq!(
            paths, expect,
            "no node_modules, no skip/, not through the link"
        );
        let file = ix.search("file.txt")[0];
        assert_eq!(ix.size(file), Some(5));
        assert_eq!(ix.kind(ix.search("link")[0]), LINK);
        assert_eq!(progress.found.load(Relaxed), 7);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn exclusions_and_mounts_to_skip() {
        let skip = Exclusions::new(
            &[
                "target".into(),
                " /var/lib/docker/ ".into(),
                "~/Steam".into(),
                "".into(),
            ],
            Some(Path::new("/home/u")),
        );
        assert!(skip.names.contains(&b"target"[..]) && skip.names.len() == 1);
        assert!(skip.paths.contains(Path::new("/var/lib/docker")));
        assert!(skip.paths.contains(Path::new("/home/u/Steam")));

        let mounts = "/dev/mapper/root / ext4 rw 0 0\nproc /proc proc rw 0 0\n\
                      tmpfs /run tmpfs rw 0 0\n/dev/sdb1 /run/media/u/USB\\040Stick vfat rw 0 0\n\
                      portal /run/user/1000/doc fuse.portal rw 0 0\n/dev/sdc1 /mnt/win fuseblk rw 0 0\n\
                      /dev/loop0 /snap/core/1 squashfs ro 0 0\n";
        assert_eq!(
            skipped_mounts(mounts),
            [
                PathBuf::from("/proc"),
                PathBuf::from("/run/user/1000/doc"),
                PathBuf::from("/snap/core/1")
            ]
        );
        assert_eq!(unescape("/a\\040b\\134"), b"/a b\\");
    }
}
