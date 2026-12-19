//! Native file dialogs through the XDG desktop portal (FileChooser over zbus, no GTK).

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::blocking::{Connection, Proxy, proxy::SignalIterator};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";

/// A choice of file types in the Open dialog: its name and the MIME types it shows, e.g.
/// `("Images", &["image/png", "image/jpeg"])`.
pub type Filter<'a> = (&'a str, &'a [&'a str]);

/// Blocks until the user answers: call it from a background thread. Ok(None) = cancelled.
/// Err = no usable portal (caller falls back to its own path box). `filters`: none shows all
/// files; the first is chosen at first.
pub fn open_files(
    title: &str,
    folder: Option<&Path>,
    filters: &[Filter],
) -> zbus::Result<Option<Vec<PathBuf>>> {
    let mut options = HashMap::from([("multiple", true.into())]);
    if !filters.is_empty() {
        // a(sa(us)): a name, then (1 = MIME type, the type) pairs.
        let filters: Vec<(&str, Vec<(u32, &str)>)> = (filters.iter())
            .map(|(name, types)| (*name, types.iter().map(|t| (1, *t)).collect()))
            .collect();
        options.insert("filters", filters.into());
    }
    choose("OpenFile", title, folder, options)
}

/// Like [`open_files`], for one folder.
pub fn pick_folder(title: &str, folder: Option<&Path>) -> zbus::Result<Option<PathBuf>> {
    let options = HashMap::from([("directory", true.into())]);
    let paths = choose("OpenFile", title, folder, options)?;
    Ok(paths.and_then(|paths| paths.into_iter().next()))
}

/// Like [`open_files`], for one file to save, suggesting `name`.
pub fn save_file(title: &str, folder: Option<&Path>, name: &str) -> zbus::Result<Option<PathBuf>> {
    let options = HashMap::from([("current_name", name.into())]);
    let paths = choose("SaveFile", title, folder, options)?;
    Ok(paths.and_then(|paths| paths.into_iter().next()))
}

/// Calls a FileChooser method and waits for its Request's Response: the chosen paths, None
/// when cancelled or nothing local was chosen.
fn choose(
    method: &str,
    title: &str,
    folder: Option<&Path>,
    mut options: HashMap<&str, Value<'_>>,
) -> zbus::Result<Option<Vec<PathBuf>>> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let conn = Connection::session()?;
    let token = format!(
        "mi_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let sender = conn
        .unique_name()
        .expect("bus connections have a unique name");
    let request = request_path(sender.as_str(), &token);
    // Listen before asking, or a quick answer could come before we subscribe.
    let mut responses = subscribe(&conn, &request)?;
    options.insert("handle_token", token.into());
    if let Some(folder) = folder {
        // Bytes plus NUL rather than a string, so folders that aren't UTF-8 work.
        let mut bytes = folder.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        options.insert("current_folder", bytes.into());
    }
    let chooser = Proxy::new(
        &conn,
        DESKTOP,
        DESKTOP_PATH,
        "org.freedesktop.portal.FileChooser",
    )?;
    // shortcut: eframe doesn't expose the Wayland/X11 window handle, so the dialog isn't attached
    // to our window (parent_window ""); pass "wayland:<handle>"/"x11:<xid>" once eframe does.
    let handle: OwnedObjectPath = chooser.call(method, &("", title, options))?;
    // Portals older than 0.9 ignore handle_token and pick their own path.
    if handle.as_str() != request {
        responses = subscribe(&conn, handle.as_str())?;
    }
    let response = responses
        .next()
        .ok_or_else(|| zbus::Error::Failure("the portal went away".into()))?;
    let (code, mut results) = response
        .body()
        .deserialize::<(u32, HashMap<String, OwnedValue>)>()?;
    // 0 = chosen, 1 = cancelled, 2 = ended another way.
    let uris: Vec<String> = match results.remove("uris") {
        Some(uris) if code == 0 => uris.try_into()?,
        _ => return Ok(None),
    };
    let paths: Vec<PathBuf> = uris.iter().filter_map(|uri| path_from_uri(uri)).collect();
    Ok(Some(paths).filter(|paths| !paths.is_empty()))
}

/// The Response signal of the portal Request at `path`.
fn subscribe(conn: &Connection, path: &str) -> zbus::Result<SignalIterator<'static>> {
    Proxy::new(conn, DESKTOP, path, "org.freedesktop.portal.Request")?.receive_signal("Response")
}

/// Where the portal puts the Request for our `token`: `:1.42` becomes `.../request/1_42/<token>`.
fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{DESKTOP_PATH}/request/{sender}/{token}")
}

/// `file:///home/me/a%20b.txt` -> `/home/me/a b.txt`; None for other schemes and remote hosts.
/// Decodes to bytes, so names that aren't UTF-8 survive.
pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest).as_bytes();
    if path.first() != Some(&b'/') {
        return None;
    }
    let hex = |digit: u8| (digit as char).to_digit(16).map(|d| d as u8);
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path;
    while let [first, tail @ ..] = rest {
        if let [b'%', hi, lo, after @ ..] = rest
            && let (Some(hi), Some(lo)) = (hex(*hi), hex(*lo))
        {
            bytes.push(hi << 4 | lo);
            rest = after;
        } else {
            // Not a valid escape: keep the character as written.
            bytes.push(*first);
            rest = tail;
        }
    }
    Some(OsString::from_vec(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(bytes: &[u8]) -> Option<PathBuf> {
        Some(OsString::from_vec(bytes.to_vec()).into())
    }

    #[test]
    fn decodes_file_uris() {
        let cases: [(&str, &[u8]); 6] = [
            ("file:///home/me/a%20b.txt", b"/home/me/a b.txt"),
            ("file:///tmp/caf%C3%A9", "/tmp/café".as_bytes()),
            (
                "file:///tmp/notes [v2] é+1.txt",
                "/tmp/notes [v2] é+1.txt".as_bytes(),
            ),
            ("file://localhost/tmp/x%2fy", b"/tmp/x/y"),
            ("file:///tmp/100%/%zz%4", b"/tmp/100%/%zz%4"),
            ("file:///tmp/latin1-%E9", b"/tmp/latin1-\xE9"),
        ];
        for (uri, expected) in cases {
            assert_eq!(path_from_uri(uri), path(expected), "{uri}");
        }
    }

    #[test]
    fn rejects_non_local_uris() {
        for uri in [
            "https://example.com/a",
            "sftp://host/a",
            "file://server/share/a",
            "file://localhost",
            "/tmp/a",
        ] {
            assert_eq!(path_from_uri(uri), None, "{uri}");
        }
    }

    #[test]
    fn request_path_uses_sender_without_colon_and_dots() {
        assert_eq!(
            request_path(":1.42", "mi_7_0"),
            "/org/freedesktop/portal/desktop/request/1_42/mi_7_0"
        );
    }
}
