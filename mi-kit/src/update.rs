//! Looks for a newer release of the app on GitHub, in the background, and shows it on the
//! version label next to the gear.

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;

const REPO: &str = "Bean41Dev/mi-apps";

pub struct Updates {
    app: &'static str,
    version: &'static str,
    /// The newest release's version, once found and newer than ours.
    newer: Arc<Mutex<Option<String>>>,
}

impl Updates {
    /// `version` is the app's own, `env!("CARGO_PKG_VERSION")`. Doesn't check until
    /// `check_in_background`.
    pub fn new(app: &'static str, version: &'static str) -> Self {
        Self {
            app,
            version,
            newer: Arc::default(),
        }
    }

    /// Checks now and then once a day, for apps left running. Offline, rate-limited or
    /// without `curl`, there's simply no update shown.
    pub fn check_in_background(&self, ctx: &egui::Context) {
        let (app, version, ctx) = (self.app, self.version, ctx.clone());
        let newer = Arc::clone(&self.newer);
        thread::spawn(move || {
            loop {
                if let Some(found) = fetch_newest(app).filter(|v| is_newer(v, version)) {
                    *newer.lock().unwrap() = Some(found);
                    ctx.request_repaint();
                }
                thread::sleep(Duration::from_secs(24 * 60 * 60));
            }
        });
    }

    /// The faint "v0.1.0" label, "↑ v0.1.0" in the link colour once a newer release is out.
    /// Clicking opens the release notes of the newer release, else of this version.
    pub fn version_label(&self, ui: &mut egui::Ui) {
        let newer = self.newer.lock().unwrap().clone();
        let (text, hint) = match &newer {
            Some(v) => (
                egui::RichText::new(format!("↑ v{}", self.version))
                    .small()
                    .color(ui.visuals().hyperlink_color),
                format!("Version {v} is out: click to see what's new"),
            ),
            None => (
                egui::RichText::new(format!("v{}", self.version))
                    .small()
                    .weak(),
                "Release notes".to_owned(),
            ),
        };
        let tag = format!("{}-v{}", self.app, newer.as_deref().unwrap_or(self.version));
        let label = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
        if label
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(hint)
            .clicked()
        {
            let url = format!("https://github.com/{REPO}/releases/tag/{tag}");
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
}

// shortcut: uses the `curl` program rather than an HTTP client crate (no TLS stack in the
// binary); bundle a client if curl turns out to be missing on real systems.
fn fetch_newest(app: &str) -> Option<String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "30", &url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| newest(&String::from_utf8_lossy(&out.stdout), app))?
}

/// The highest `<app>-v<x.y.z>` among the `tag_name`s in the releases JSON. Other apps'
/// tags and versions that aren't plain numbers (pre-releases) are skipped.
fn newest(json: &str, app: &str) -> Option<String> {
    let prefix = format!("{app}-v");
    json.split("\"tag_name\"")
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start().strip_prefix(':')?.trim_start();
            let rest = rest.strip_prefix('"')?;
            let version = rest[..rest.find('"')?].strip_prefix(&prefix)?;
            Some((parse(version)?, version.to_owned()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, version)| version)
}

fn parse(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}

fn is_newer(version: &str, current: &str) -> bool {
    matches!((parse(version), parse(current)), (Some(a), Some(b)) if a > b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_newest_release_of_this_app() {
        // Pretty-printed like the API, newest release first but not necessarily highest.
        let json = r#"[
          { "tag_name": "mi-tasker-v0.3.0", "name": "x" },
          { "tag_name": "mi-noter-v0.1.9" },
          { "tag_name": "mi-noter-v0.1.10" },
          { "tag_name": "mi-noter-v0.2.0-rc1" },
          { "tag_name":"mi-noter-v0.1.2" }
        ]"#;
        assert_eq!(newest(json, "mi-noter").as_deref(), Some("0.1.10"));
        assert_eq!(newest(json, "mi-tasker").as_deref(), Some("0.3.0"));
        assert_eq!(newest(json, "mi-other"), None);
        assert_eq!(newest("", "mi-noter"), None);
        assert_eq!(
            newest(r#"{"message":"API rate limit exceeded"}"#, "mi-noter"),
            None
        );
    }

    #[test]
    fn compares_versions_as_numbers() {
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
    }
}
