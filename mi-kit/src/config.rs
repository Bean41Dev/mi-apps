//! Per-app settings files: `key=value` lines in `$XDG_CONFIG_HOME/<app>/settings`.

use std::env;
use std::path::PathBuf;

/// `$XDG_CONFIG_HOME/<app>/settings`, else `$HOME/.config/<app>/settings`.
pub fn settings_path(app: &str) -> Option<PathBuf> {
    // The XDG spec says to ignore an empty or relative XDG_CONFIG_HOME.
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join(app).join("settings"))
}

/// `$XDG_STATE_HOME/<app>/<name>`, else `~/.local/state/<app>/<name>`: where XDG puts
/// history like recent files, the last session and the window's size.
pub fn state_path(app: &str, name: &str) -> Option<PathBuf> {
    // The XDG spec says to ignore an empty or relative XDG_STATE_HOME.
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join(app).join(name))
}

/// The saved settings text, or "" when missing/unreadable.
pub fn load_settings(app: &str) -> String {
    settings_path(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

/// Best effort: a failure only means the choice isn't remembered next time.
pub fn save_settings(app: &str, text: &str) {
    let Some(path) = settings_path(app) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = crate::fs::write_atomic(&path, text.as_bytes());
}

/// `key=value` lines with key and value trimmed; lines without '=' are skipped.
pub fn entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_trimmed_and_lines_without_equals_skipped() {
        let text = " theme = dark \n# just a note\n\nname=a=b\n=empty key\n";
        assert_eq!(
            entries(text).collect::<Vec<_>>(),
            [("theme", "dark"), ("name", "a=b"), ("", "empty key")]
        );
    }
}
