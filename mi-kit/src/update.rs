//! Updates from GitHub releases: a check for a newer release, the version label next to the
//! gear (↑ when one is out), and a small Updates window that links the release notes and
//! installs the new version in place of the running binary.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::{env, fs, thread};

use eframe::egui;

const REPO: &str = "Bean41Dev/mi-apps";
/// Only these builds are published (see release.sh), so only they can update themselves.
const PUBLISHED: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));

#[derive(Clone, PartialEq, Debug)]
enum State {
    NotChecked,
    Checking,
    UpToDate,
    CheckFailed,
    Available(String),
    Installing(String),
    /// Installed; the app runs the new version after a restart.
    Installed(String),
    InstallFailed(String, String),
}

impl State {
    /// The newer release, once one is known.
    fn newer(&self) -> Option<&str> {
        match self {
            Self::Available(v) | Self::Installing(v) | Self::Installed(v) => Some(v),
            Self::InstallFailed(v, _) => Some(v),
            _ => None,
        }
    }
}

pub struct Updates {
    app: &'static str,
    version: &'static str,
    /// Where this binary was started from. Read at start: once an update has replaced the
    /// file, the running process's path no longer points to it.
    exe: Option<PathBuf>,
    state: Arc<Mutex<State>>,
    open: bool,
    restart: bool,
}

impl Updates {
    /// `version` is the app's own, `env!("CARGO_PKG_VERSION")`. Nothing is checked until
    /// `check` (tests stay off the network).
    pub fn new(app: &'static str, version: &'static str) -> Self {
        Self {
            app,
            version,
            exe: env::current_exe().ok(),
            state: Arc::new(Mutex::new(State::NotChecked)),
            open: false,
            restart: false,
        }
    }

    /// Looks for a newer release on a background thread, unless a check or an install is
    /// under way. Offline, rate-limited or without `curl`, the check just fails quietly.
    pub fn check(&self, ctx: &egui::Context) {
        {
            let mut state = self.state.lock().unwrap();
            if matches!(
                *state,
                State::Checking | State::Installing(_) | State::Installed(_)
            ) {
                return;
            }
            *state = State::Checking;
        }
        let (app, version, ctx) = (self.app, self.version, ctx.clone());
        let state = Arc::clone(&self.state);
        thread::spawn(move || {
            let found = match fetch_newest(app) {
                None => State::CheckFailed,
                Some(Some(v)) if is_newer(&v, version) => State::Available(v),
                Some(_) => State::UpToDate,
            };
            *state.lock().unwrap() = found;
            ctx.request_repaint();
        });
    }

    /// The faint "v0.1.0" label, "↑ v0.1.0" in the link colour once a newer release is out.
    /// Clicking it opens the Updates window.
    pub fn version_label(&mut self, ui: &mut egui::Ui) {
        let newer = self.state.lock().unwrap().newer().map(str::to_owned);
        let (text, hint) = match &newer {
            Some(v) => (
                egui::RichText::new(format!("↑ v{}", self.version))
                    .small()
                    .color(ui.visuals().hyperlink_color),
                format!("Version {v} is available"),
            ),
            None => (
                egui::RichText::new(format!("v{}", self.version))
                    .small()
                    .weak(),
                "Updates".to_owned(),
            ),
        };
        let label = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
        if label
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(hint)
            .clicked()
        {
            self.open = true;
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The Updates window, while it's open. Returns true when the user asks to restart into
    /// the installed version: the app should then close the normal way (asking about unsaved
    /// work), call `cancel_restart` if it doesn't, and `restart_on_exit` from `App::on_exit`.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if !self.open {
            return false;
        }
        let state = self.state.lock().unwrap().clone();
        let can_install = PUBLISHED && self.exe.is_some();
        let (mut close, mut check, mut install, mut restart) = (false, false, None, false);
        let modal = egui::Modal::new(egui::Id::unique("updates")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(format!("{} {}", self.app, self.version));
            ui.add_space(8.0);
            match &state {
                State::NotChecked => {
                    ui.label("Not checked for updates yet.");
                }
                State::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking for updates…");
                    });
                }
                State::UpToDate => {
                    ui.label("This is the latest version.");
                }
                State::CheckFailed => {
                    ui.label("Couldn't reach GitHub to check for updates.");
                }
                State::Available(v) => {
                    ui.label(egui::RichText::new(format!("Version {v} is available.")).strong());
                    if !can_install {
                        ui.weak("This build can't update itself; reinstall it the way you installed it.");
                    }
                }
                State::Installing(v) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Downloading and installing {v}…"));
                    });
                }
                State::Installed(v) => {
                    ui.label(format!("Version {v} is installed. Restart to use it."));
                }
                State::InstallFailed(v, error) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Couldn't install {v}: {error}"),
                    );
                }
            }
            ui.add_space(6.0);
            let (notes_version, notes_label) = match state.newer() {
                Some(v) => (v.to_owned(), format!("What's new in {v}")),
                None => (
                    self.version.to_owned(),
                    format!("Release notes for {}", self.version),
                ),
            };
            ui.hyperlink_to(notes_label, release_url(self.app, &notes_version));
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("Close").clicked();
                match &state {
                    State::Available(v) | State::InstallFailed(v, _) if can_install => {
                        if ui.button(format!("Update to {v}")).clicked() {
                            install = Some(v.clone());
                        }
                    }
                    State::Installed(_) => restart = ui.button("Restart now").clicked(),
                    State::NotChecked | State::UpToDate | State::CheckFailed => {
                        check = ui.button("Check now").clicked();
                    }
                    _ => {}
                }
            });
        });
        if check {
            self.check(ctx);
        }
        if let (Some(version), Some(exe)) = (install, self.exe.clone()) {
            self.install(ctx, version, exe);
        }
        if restart {
            self.restart = true;
        }
        if close || restart || modal.should_close() {
            self.open = false;
        }
        restart
    }

    fn install(&self, ctx: &egui::Context, version: String, exe: PathBuf) {
        *self.state.lock().unwrap() = State::Installing(version.clone());
        let (app, ctx) = (self.app, ctx.clone());
        let state = Arc::clone(&self.state);
        thread::spawn(move || {
            let base = format!("https://github.com/{REPO}/releases/download");
            *state.lock().unwrap() = match download_and_replace(&base, app, &version, &exe) {
                Ok(()) => State::Installed(version),
                Err(e) => State::InstallFailed(version, e),
            };
            ctx.request_repaint();
        });
    }

    /// The app didn't close after all (e.g. the user cancelled at an unsaved file).
    pub fn cancel_restart(&mut self) {
        self.restart = false;
    }

    /// Call from `App::on_exit`: starts the installed version with `args`, if the user asked
    /// for a restart.
    pub fn restart_on_exit<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) {
        if self.restart
            && let Some(exe) = &self.exe
        {
            // Best effort: if it fails, the user starts the app again themselves.
            let _ = Command::new(exe).args(args).stdin(Stdio::null()).spawn();
        }
    }
}

fn release_url(app: &str, version: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/{app}-v{version}")
}

// shortcut: uses the `curl`, `sha256sum` and `tar` programs (as install.sh does) rather than
// crates for HTTP/TLS, hashing and archives; bundle them if those tools turn out to be missing.
/// None: couldn't check. Some(None): no release of this app yet.
fn fetch_newest(app: &str) -> Option<Option<String>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "30", &url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| newest(&String::from_utf8_lossy(&out.stdout), app))
}

/// Downloads `<base>/<app>-v<version>/<app>-x86_64-linux.tar.gz` and its `.sha256`, checks it,
/// and puts the binary in place of `exe` (atomically, keeping its permissions). On any
/// failure `exe` is left as it was.
fn download_and_replace(base: &str, app: &str, version: &str, exe: &Path) -> Result<(), String> {
    let asset = format!("{app}-x86_64-linux.tar.gz");
    let url = format!("{base}/{app}-v{version}/{asset}");
    let dir = env::temp_dir().join(format!("{app}-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let result = (|| {
        run(&dir, "curl", &["-fsSL", "--max-time", "600", "-O", &url])?;
        run(
            &dir,
            "curl",
            &["-fsSL", "--max-time", "60", "-O", &format!("{url}.sha256")],
        )?;
        run(
            &dir,
            "sha256sum",
            &["-c", "--quiet", &format!("{asset}.sha256")],
        )?;
        run(&dir, "tar", &["-xzf", &asset, app])?;
        let binary = fs::read(dir.join(app)).map_err(|e| e.to_string())?;
        crate::fs::write_atomic(exe, &binary)
            .map_err(|e| format!("couldn't replace {}: {e}", exe.display()))
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let last = stderr.trim().lines().last().unwrap_or("").to_owned();
    Err(format!("{program} failed: {last}"))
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
    use std::os::unix::fs::PermissionsExt;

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

    /// A release folder laid out like GitHub's download URLs, served through file://.
    fn fake_release(root: &Path, binary: &[u8], good_checksum: bool) -> String {
        let release = root.join("mi-x-v9.9.9");
        let stage = root.join("stage");
        fs::create_dir_all(&release).unwrap();
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("mi-x"), binary).unwrap();
        let asset = "mi-x-x86_64-linux.tar.gz";
        let tar = Command::new("tar")
            .args(["-czf", release.join(asset).to_str().unwrap(), "-C"])
            .arg(&stage)
            .arg("mi-x")
            .status()
            .unwrap();
        assert!(tar.success());
        let sum = Command::new("sha256sum")
            .arg(asset)
            .current_dir(&release)
            .output()
            .unwrap();
        let mut sum = String::from_utf8(sum.stdout).unwrap();
        if !good_checksum {
            sum.replace_range(..4, "0000");
        }
        fs::write(release.join(format!("{asset}.sha256")), sum).unwrap();
        format!("file://{}", root.display())
    }

    #[test]
    fn update_replaces_the_binary_only_when_the_checksum_matches() {
        let root = env::temp_dir().join(format!("mi-kit-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let exe = root.join("installed-mi-x");
        fs::write(&exe, "old binary").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();

        let base = fake_release(&root.join("bad"), b"tampered", false);
        let err = download_and_replace(&base, "mi-x", "9.9.9", &exe).unwrap_err();
        assert!(err.starts_with("sha256sum failed"), "{err}");
        assert_eq!(fs::read(&exe).unwrap(), b"old binary", "left alone");

        let base = fake_release(&root.join("good"), b"new binary", true);
        download_and_replace(&base, "mi-x", "9.9.9", &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new binary");
        let mode = fs::metadata(&exe).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "still executable");

        let err = download_and_replace(&base, "mi-x", "1.0.0", &exe).unwrap_err();
        assert!(err.starts_with("curl failed"), "{err}");
        fs::remove_dir_all(&root).unwrap();
    }
}
