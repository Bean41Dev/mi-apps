//! One window for all launches: the first instance of an app listens on a Unix socket in
//! `$XDG_RUNTIME_DIR`; a later launch (`mi-noter file…`, "Open with", a hotkey) hands its files
//! to it there and exits. Message: the launch's activation token (`$XDG_ACTIVATION_TOKEN`, to
//! bring the window to the front on Wayland; may be empty), then the absolute paths, each
//! followed by a NUL; the answer: one byte once the running instance took them.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui;

/// Per display, so the app on another display (e.g. over SSH) gets a window of its own.
/// None without `$XDG_RUNTIME_DIR`: then every launch is its own window.
pub fn socket_path(app: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let display = std::env::var("WAYLAND_DISPLAY")
        .or_else(|_| std::env::var("DISPLAY"))
        .unwrap_or_default()
        .replace('/', "_");
    Some(PathBuf::from(dir).join(format!("{app}-{display}.sock")))
}

/// Gives `paths` to the running instance, which comes to the front; true when it took them.
pub fn hand_over(socket: &Path, token: Option<&str>, paths: &[PathBuf]) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let mut message = token.unwrap_or_default().as_bytes().to_vec();
    message.push(0);
    for path in paths {
        message.extend_from_slice(path.as_os_str().as_bytes());
        message.push(0);
    }
    let mut taken = [0];
    // An instance that doesn't answer (hung, quitting): open a window of our own instead.
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .is_ok()
        && stream.write_all(&message).is_ok()
        && stream.shutdown(Shutdown::Write).is_ok()
        && stream.read_exact(&mut taken).is_ok()
}

/// Takes the socket, or None when another instance is listening there.
pub fn bind(socket: &Path) -> Option<UnixListener> {
    match UnixListener::bind(socket) {
        Ok(listener) => Some(listener),
        // Left behind by an instance that crashed, unless one is listening after all.
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(socket).is_ok() {
                return None;
            }
            std::fs::remove_file(socket).ok()?;
            UnixListener::bind(socket).ok()
        }
        Err(_) => None,
    }
}

/// Listening as the running instance.
pub struct Server {
    socket: PathBuf,
}

impl Server {
    /// Hands the next launch the socket: before restarting after an update, the new version
    /// must not give its files to this one, which is quitting.
    pub fn stop(&self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Later launches go to `launched` (on a thread of its own): their files and activation
/// token. Stops listening once that returns false.
pub fn serve(
    listener: UnixListener,
    socket: PathBuf,
    launched: impl Fn(Vec<PathBuf>, Option<String>) -> bool + Send + 'static,
    ctx: egui::Context,
) -> Server {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut message = Vec::new();
            // A launch that connects and then says nothing mustn't hold up the next one.
            if stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .and_then(|()| stream.read_to_end(&mut message))
                .is_err()
            {
                continue;
            }
            let mut fields = message.split(|&b| b == 0);
            let token = fields
                .next()
                .filter(|t| !t.is_empty())
                .map(|t| String::from_utf8_lossy(t).into_owned());
            let paths = fields
                .filter(|p| !p.is_empty())
                .map(|p| PathBuf::from(OsStr::from_bytes(p)))
                .collect();
            if !launched(paths, token) {
                return;
            }
            // Enough on X11; on Wayland it takes the token (see `wayland::Wayland::activate`).
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
            let _ = stream.write_all(b"1");
        }
    });
    Server { socket }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_launch_hands_its_files_to_the_running_one() {
        let socket = std::env::temp_dir().join(format!("mi-kit-{}.sock", std::process::id()));
        // A socket file left behind by a crashed instance: nobody takes the files...
        drop(UnixListener::bind(&socket).unwrap());
        assert!(!hand_over(&socket, None, &[PathBuf::from("/a")]));

        // ...and the next instance takes over the socket.
        let listener = bind(&socket).expect("a stale socket is replaced");
        let (tx, rx) = std::sync::mpsc::channel();
        let launched = move |paths, token| tx.send((paths, token)).is_ok();
        let server = serve(listener, socket.clone(), launched, egui::Context::default());

        let paths = [
            PathBuf::from("/a b.txt"),
            PathBuf::from(OsStr::from_bytes(b"/caf\xE9")),
        ];
        assert!(hand_over(&socket, Some("tok"), &paths));
        let Ok((got, token)) = rx.recv() else {
            panic!("no files")
        };
        assert_eq!(got, paths, "names that aren't UTF-8 too");
        assert_eq!(token.as_deref(), Some("tok"));
        assert!(hand_over(&socket, None, &[]), "no files: just to the front");
        let Ok((paths, token)) = rx.recv() else {
            panic!("nothing")
        };
        assert!(paths.is_empty() && token.is_none());

        server.stop();
        assert!(!hand_over(&socket, None, &[PathBuf::from("/a")]), "stopped");
    }
}
