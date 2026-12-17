//! Saving files without ever leaving a half-written one behind.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Replaces the file's contents safely: writes a temp file next to it and renames it over, so a
/// crash leaves either the old or the new contents. Symlinks are followed, so a link stays a
/// link and the real file gets the new contents (a dangling link creates its target).
///
/// Writes in place instead when replacing the file would change something the user can see:
/// other hard links (they'd keep the old contents), another owner (the copy would be ours), a
/// group we can't give the copy, or a folder we can't create files in.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let path = follow_links(path)?;
    let old = match fs::metadata(&path) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(meta) = &old
        && (meta.nlink() > 1 || meta.uid() != rustix::process::geteuid().as_raw())
    {
        return write_in_place(&path, bytes);
    }
    let (tmp, mut file) = match create_temp(&path) {
        Ok(temp) => temp,
        Err(e) if e.kind() == ErrorKind::PermissionDenied && old.is_some() => {
            return write_in_place(&path, bytes);
        }
        Err(e) => return Err(e),
    };
    // Keep the group, so a file shared through a group stays shared. We may not be in it.
    if let Some(meta) = &old
        && file.metadata().map_or(true, |m| m.gid() != meta.gid())
        && std::os::unix::fs::fchown(&file, None, Some(meta.gid())).is_err()
    {
        let _ = fs::remove_file(&tmp);
        return write_in_place(&path, bytes);
    }
    let written = (|| {
        // Before writing, so the contents are never readable with looser permissions.
        if let Some(meta) = &old {
            file.set_permissions(meta.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, &path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// The real file behind any symlinks; relative targets are relative to the link's folder.
fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    // Linux's own limit (MAXSYMLINKS), so a loop ends with the same error the kernel gives.
    for _ in 0..40 {
        match fs::read_link(&path) {
            // Joining an absolute target replaces the folder.
            Ok(target) => path = path.parent().unwrap_or(Path::new("")).join(target),
            // InvalidInput: not a symlink. NotFound: a new file.
            Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => {
                return Ok(path);
            }
            Err(e) => return Err(e),
        }
    }
    Err(rustix::io::Errno::LOOP.into())
}

/// A new, uniquely named `.<name>.<pid>.<n>.tmp` in the file's folder, so the rename stays on
/// one filesystem. New files get the default mode (0o666 minus umask).
fn create_temp(path: &Path) -> io::Result<(PathBuf, File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a file path"));
    };
    loop {
        let mut tmp_name = OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp = path.with_file_name(tmp_name);
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            // Left over from a crashed process that had our pid.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            opened => return opened.map(|file| (tmp, file)),
        }
    }
}

fn write_in_place(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// A fresh folder under /tmp, unique per test.
    fn folder(test: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("mi-kit-fs-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn replaces_contents_and_keeps_the_mode() {
        let root = folder("mode");
        let file = root.join("notes.txt");
        fs::write(&file, "old contents, longer than the new").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();

        write_atomic(&file, b"new").unwrap();
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        let text = fs::read_to_string(&file).unwrap();
        let left = names(&root);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(text, "new");
        assert_eq!(mode, 0o640);
        assert_eq!(left, ["notes.txt"], "no temp file left behind");
    }

    #[test]
    fn writes_through_symlinks_and_keeps_them() {
        let root = folder("links");
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("real"), "old").unwrap();
        symlink(root.join("real"), root.join("absolute")).unwrap();
        // A relative chain: each target is relative to its own link's folder.
        symlink("sub/second", root.join("first")).unwrap();
        symlink("../real", root.join("sub/second")).unwrap();
        symlink("looped", root.join("looped")).unwrap();

        write_atomic(&root.join("absolute"), b"via absolute").unwrap();
        let via_absolute = fs::read_to_string(root.join("real")).unwrap();
        write_atomic(&root.join("first"), b"via chain").unwrap();
        let via_chain = fs::read_to_string(root.join("real")).unwrap();
        let still_links = ["absolute", "first", "sub/second"]
            .map(|link| fs::symlink_metadata(root.join(link)).unwrap().is_symlink());
        let looped = write_atomic(&root.join("looped"), b"never");
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(via_absolute, "via absolute");
        assert_eq!(via_chain, "via chain");
        assert_eq!(still_links, [true; 3]);
        assert_eq!(
            looped.unwrap_err().raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );
    }

    #[test]
    fn keeps_a_secondary_group() {
        // Needs a group we're in besides our primary one; skip where there's none.
        let id = |flag| {
            let out = std::process::Command::new("id").arg(flag).output().unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let primary = id("-g");
        let Some(gid) = id("-G")
            .split_whitespace()
            .find(|g| *g != primary.trim())
            .and_then(|g| g.parse().ok())
        else {
            return;
        };
        let dir = folder("group");
        let file = dir.join("shared.txt");
        fs::write(&file, "old").unwrap();
        std::os::unix::fs::chown(&file, None, Some(gid)).unwrap();
        write_atomic(&file, b"new").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(fs::metadata(&file).unwrap().gid(), gid);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hard_linked_file_is_written_in_place() {
        let root = folder("hardlink");
        fs::write(root.join("a"), "old").unwrap();
        fs::hard_link(root.join("a"), root.join("b")).unwrap();

        write_atomic(&root.join("a"), b"new").unwrap();
        let (a, b) = (
            fs::read_to_string(root.join("a")).unwrap(),
            fs::read_to_string(root.join("b")).unwrap(),
        );
        let links = fs::metadata(root.join("a")).unwrap().nlink();
        fs::remove_dir_all(&root).unwrap();

        assert_eq!((a.as_str(), b.as_str()), ("new", "new"));
        assert_eq!(links, 2, "still the same file");
    }

    #[test]
    fn creates_new_files_and_dangling_link_targets() {
        let root = folder("new");
        symlink("target", root.join("dangling")).unwrap();

        write_atomic(&root.join("fresh"), b"fresh").unwrap();
        write_atomic(&root.join("dangling"), b"target").unwrap();
        let fresh = fs::read_to_string(root.join("fresh")).unwrap();
        let target = fs::read_to_string(root.join("target")).unwrap();
        let dangling_is_link = fs::symlink_metadata(root.join("dangling"))
            .unwrap()
            .is_symlink();
        let left = names(&root);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(fresh, "fresh");
        assert_eq!(target, "target");
        assert!(dangling_is_link);
        assert_eq!(left, ["dangling", "fresh", "target"]);
    }
}
