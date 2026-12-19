//! How an app starts.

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
