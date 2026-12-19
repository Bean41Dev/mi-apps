//! How an app starts, and opening things in the user's own apps: files, the file manager
//! (highlighting a file) and a terminal.

use std::env;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Started from a terminal: starts again in the background, detached from the terminal, so
/// the terminal is free at once. True when that worked and this process should end. Debug
/// builds stay in the foreground, with their output in the terminal.
pub fn run_in_background() -> bool {
    use std::io::IsTerminal;
    use std::os::unix::process::CommandExt;
    if cfg!(debug_assertions) || !std::io::stdin().is_terminal() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut command = std::process::Command::new(exe);
    command
        .args(std::env::args_os().skip(1))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Safety: setsid is async-signal-safe. A session of its own: closing the terminal
    // doesn't take the app with it.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
    command.spawn().is_ok()
}

/// Opens `path` in the app the desktop uses for it (xdg-open).
pub fn open(path: &Path) -> Result<(), String> {
    spawn_detached(Command::new("xdg-open").arg(path))
        .map_err(|e| format!("Couldn't start xdg-open: {e}"))
}

/// Opens the file manager with `file` selected (org.freedesktop.FileManager1, which Dolphin,
/// Nautilus, Nemo and Thunar implement), else opens its folder via xdg-open. Runs on a thread:
/// starting the file manager can take a moment and must not freeze the UI.
pub fn show_in_file_manager(file: PathBuf) {
    std::thread::spawn(move || {
        let shown = zbus::blocking::Connection::session().and_then(|conn| {
            conn.call_method(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                Some("org.freedesktop.FileManager1"),
                "ShowItems",
                &(vec![file_uri(&file)], ""),
            )
        });
        if shown.is_err()
            && let Some(dir) = file.parent()
        {
            let _ = spawn_detached(Command::new("xdg-open").arg(dir));
        }
    });
}

/// Opens the user's terminal in `dir`.
pub fn open_terminal(dir: &Path) -> Result<(), String> {
    let mut words = terminal_command().ok_or("No terminal found; set $TERMINAL")?;
    let program = words.remove(0);
    let launch = {
        let (program, dir) = (program.clone(), dir.to_owned());
        move || {
            let mut cmd = Command::new(&program);
            cmd.args(&words)
                .args(working_dir_args(&program, &dir))
                .current_dir(&dir);
            cmd
        }
    };
    if program.rsplit('/').next() == Some("ghostty") {
        // A running single-instance ghostty takes a plain launch over but drops its
        // --working-directory; its `+new-window` action (1.2+) passes the directory on.
        // With no instance running that fails, and a plain launch becomes the instance.
        let dir = dir.to_owned();
        std::thread::spawn(move || {
            let ipc = Command::new(&program)
                .arg("+new-window")
                .arg(format!("--working-directory={}", dir.display()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if !ipc.is_ok_and(|s| s.success()) {
                let _ = spawn_detached(&mut launch());
            }
        });
        return Ok(());
    }
    spawn_detached(&mut launch()).map_err(|e| format!("Couldn't start {program}: {e}"))
}

/// Spawns without leaving a zombie: a thread reaps the child whenever it exits.
fn spawn_detached(cmd: &mut Command) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// `$TERMINAL`, then KDE's configured terminal, then the first common terminal on PATH.
fn terminal_command() -> Option<Vec<String>> {
    // shortcut: splits on whitespace, so quoted arguments in these settings aren't supported.
    let split = |s: &str| {
        Some(s.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).filter(|w| !w.is_empty())
    };
    if let Some(cmd) = env::var("TERMINAL").ok().and_then(|t| split(&t)) {
        return Some(cmd);
    }
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    if let Some(cmd) = config
        .and_then(|c| fs::read_to_string(c.join("kdeglobals")).ok())
        .and_then(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("TerminalApplication="))
                .and_then(split)
        })
    {
        return Some(cmd);
    }
    [
        "xdg-terminal-exec",
        "konsole",
        "gnome-terminal",
        "ptyxis",
        "kgx",
        "ghostty",
        "kitty",
        "alacritty",
        "wezterm",
        "foot",
        "xfce4-terminal",
        "xterm",
    ]
    .into_iter()
    .find(|t| on_path(t))
    .map(|t| vec![t.to_owned()])
}

fn on_path(program: &str) -> bool {
    env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|d| d.join(program).is_file()))
}

/// Each terminal's own flag for the starting directory. Terminals that run as a single
/// instance (gnome-terminal, ghostty) ignore our working directory without it.
fn working_dir_args(program: &str, dir: &Path) -> Vec<String> {
    let dir = dir.to_string_lossy();
    match program.rsplit('/').next().unwrap_or(program) {
        "konsole" => vec!["--workdir".into(), dir.into()],
        "kitty" => vec![format!("--directory={dir}")],
        "wezterm" => vec!["start".into(), "--cwd".into(), dir.into()],
        "xdg-terminal-exec" => vec![format!("--dir={dir}")],
        "gnome-terminal" | "ptyxis" | "kgx" | "ghostty" | "alacritty" | "foot"
        | "xfce4-terminal" => {
            vec![format!("--working-directory={dir}")]
        }
        // Others start their shell in the directory they're launched from.
        _ => vec![],
    }
}

/// `file://` URI with everything but unreserved characters and `/` percent-encoded.
fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(
            file_uri(Path::new("/usr/bin/brave")),
            "file:///usr/bin/brave"
        );
        assert_eq!(
            file_uri(Path::new("/home/alice/My Apps/ä#1")),
            "file:///home/alice/My%20Apps/%C3%A4%231"
        );
    }

    #[test]
    fn terminals_get_their_own_directory_flag() {
        let dir = Path::new("/opt/app");
        assert_eq!(
            working_dir_args("ghostty", dir),
            ["--working-directory=/opt/app"]
        );
        assert_eq!(
            working_dir_args("/usr/bin/konsole", dir),
            ["--workdir", "/opt/app"]
        );
        assert_eq!(
            working_dir_args("wezterm", dir),
            ["start", "--cwd", "/opt/app"]
        );
        assert!(working_dir_args("xterm", dir).is_empty());
    }
}
