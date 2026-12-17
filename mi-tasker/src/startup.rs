//! Startup tab: XDG autostart apps and systemd services (user and system), with toggles.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Layout};
use egui_extras::{Column, TableBuilder};

use crate::{systemd, table};

/// Declaration order is the Type sort order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    App,
    UserService,
    SystemService,
}

#[derive(Clone, Copy, PartialEq)]
enum SortBy {
    Name,
    Type,
    Starts,
    State,
    Detail,
    File,
}

const COLUMNS: [(&str, SortBy); 6] = [
    ("Name", SortBy::Name),
    ("Type", SortBy::Type),
    ("Starts", SortBy::Starts),
    ("State", SortBy::State),
    ("Command / description", SortBy::Detail),
    ("File", SortBy::File),
];

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::App => "App",
            Self::UserService => "User service",
            Self::SystemService => "System service",
        }
    }
}

/// What a toggle changes.
#[derive(Clone)]
enum Target {
    /// The .desktop file name and the file currently in effect (user or system copy).
    App {
        file: String,
        source: PathBuf,
    },
    Service {
        unit: String,
        system: bool,
    },
}

struct Entry {
    name: String,
    kind: Kind,
    /// Starts at login/boot (apps: not Hidden; services: unit file "enabled").
    enabled: bool,
    /// Why it won't start here whatever the toggle says, e.g. "Not for KDE".
    note: Option<String>,
    /// Services only: systemd's active/sub state, e.g. "active (running)".
    state: Option<String>,
    /// Apps: the command; services: the unit's description.
    detail: String,
    /// The .desktop or unit file.
    source: String,
    target: Target,
}

/// Filled in by background threads: loading asks systemd to scan unit files (~0.5 s), and a
/// toggle may wait on a password prompt for as long as the user takes.
#[derive(Default)]
struct Shared {
    /// None until the first load finishes.
    entries: Option<Vec<Entry>>,
    busy: bool,
    error: Option<String>,
}

enum Action {
    Refresh,
    Toggle(Target, bool),
}

pub struct StartupTab {
    shared: Arc<Mutex<Shared>>,
    requested: bool,
    filter: String,
    sort: SortBy,
    descending: bool,
    show_disabled_services: bool,
    /// Services toggled this session stay listed even when disabled, to be switched back.
    touched: HashSet<String>,
}

impl StartupTab {
    pub fn new() -> Self {
        Self {
            shared: Arc::default(),
            requested: false,
            filter: String::new(),
            sort: SortBy::Type,
            descending: false,
            show_disabled_services: false,
            touched: HashSet::new(),
        }
    }

    /// Runs `action` (if any) and then a reload on a background thread.
    fn run(&mut self, ctx: &egui::Context, action: Action) {
        self.requested = true;
        {
            let mut s = self.shared.lock().unwrap();
            s.busy = true;
            s.error = None;
        }
        let (shared, ctx) = (Arc::clone(&self.shared), ctx.clone());
        std::thread::spawn(move || {
            let result = match action {
                Action::Refresh => Ok(()),
                Action::Toggle(target, enable) => set_enabled(&target, enable),
            };
            let mut list = autostart_apps();
            list.extend(services(false));
            list.extend(services(true));
            let mut s = shared.lock().unwrap();
            (s.entries, s.busy, s.error) = (Some(list), false, result.err());
            drop(s);
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if !self.requested {
            self.run(ui.ctx(), Action::Refresh);
        }
        let mut action = None;
        // Draw under the lock, act after releasing it: `run` takes the same lock.
        {
            let shared = Arc::clone(&self.shared);
            let shared = shared.lock().unwrap();
            egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Search startup items")
                            .desired_width(220.0),
                    );
                    if ui
                        .add_enabled(!shared.busy, egui::Button::new("Refresh"))
                        .clicked()
                    {
                        action = Some(Action::Refresh);
                    }
                    ui.checkbox(&mut self.show_disabled_services, "Show disabled services");
                    if shared.busy {
                        ui.spinner();
                        ui.weak(if shared.entries.is_some() {
                            "Applying…"
                        } else {
                            "Loading…"
                        });
                    }
                    if let Some(error) = &shared.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                });
                ui.add_space(6.0);
                let Some(all) = shared.entries.as_deref() else {
                    return;
                };
                let needle = self.filter.to_lowercase();
                let mut list: Vec<&Entry> = all
                    .iter()
                    .filter(|e| match &e.target {
                        Target::Service { unit, .. } => {
                            e.enabled || self.show_disabled_services || self.touched.contains(unit)
                        }
                        Target::App { .. } => true,
                    })
                    .filter(|e| matches(e, &needle))
                    .collect();
                sort(&mut list, self.sort, self.descending);
                let (sort, descending) = (&mut self.sort, &mut self.descending);
                if let Some(toggle) = table(ui, &list, shared.busy, sort, descending) {
                    action = Some(toggle);
                }
            });
        }
        if let Some(action) = action {
            if let Action::Toggle(Target::Service { unit, .. }, _) = &action {
                self.touched.insert(unit.clone());
            }
            self.run(ui.ctx(), action);
        }
    }
}

/// Case-insensitive match on name, command/description or file; `needle` is already lowercase.
fn matches(e: &Entry, needle: &str) -> bool {
    needle.is_empty()
        || e.name.to_lowercase().contains(needle)
        || e.detail.to_lowercase().contains(needle)
        || e.source.to_lowercase().contains(needle)
}

/// Ties fall back to name (then type), so equal rows keep a stable order.
fn sort(rows: &mut [&Entry], by: SortBy, descending: bool) {
    // Starts at login first, then switched off, then entries meant for other desktops.
    let starts = |e: &Entry| (e.note.is_some(), !e.enabled);
    rows.sort_by(|a, b| {
        let lower = |s: &str| s.to_lowercase();
        let order = match by {
            SortBy::Name => std::cmp::Ordering::Equal,
            SortBy::Type => a.kind.cmp(&b.kind),
            SortBy::Starts => starts(a).cmp(&starts(b)),
            // Apps and services that aren't loaded have no state; they go after the rest.
            SortBy::State => (a.state.is_none(), &a.state).cmp(&(b.state.is_none(), &b.state)),
            SortBy::Detail => lower(&a.detail).cmp(&lower(&b.detail)),
            SortBy::File => a.source.cmp(&b.source),
        }
        .then_with(|| lower(&a.name).cmp(&lower(&b.name)))
        .then(a.kind.cmp(&b.kind));
        if descending { order.reverse() } else { order }
    });
}

/// The entries table; returns a toggle the user asked for.
fn table(
    ui: &mut egui::Ui,
    list: &[&Entry],
    busy: bool,
    sort: &mut SortBy,
    descending: &mut bool,
) -> Option<Action> {
    let mut toggle = None;
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    egui::ScrollArea::horizontal().show(ui, |ui| {
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(220.0).at_least(120.0).clip(true))
            .column(Column::initial(110.0).at_least(80.0))
            .column(Column::initial(110.0).at_least(80.0).clip(true))
            .column(Column::initial(130.0).at_least(80.0).clip(true))
            .column(Column::initial(380.0).at_least(150.0).clip(true))
            .column(Column::auto().at_least(200.0))
            .header(24.0, |mut header| {
                for (label, by) in COLUMNS {
                    header.col(|ui| {
                        let sorted = (*sort == by).then_some(*descending);
                        if table::sort_header(ui, label, sorted, false).clicked() {
                            table::toggle_sort(sort, descending, by, false);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, list.len(), |mut row| {
                    let e = list[row.index()];
                    let weak = !e.enabled || e.note.is_some();
                    let text = |ui: &mut egui::Ui, s: &str| if weak { ui.weak(s) } else { ui.label(s) };
                    row.col(|ui| {
                        text(ui, &e.name);
                    });
                    row.col(|ui| {
                        text(ui, e.kind.label());
                    });
                    row.col(|ui| match &e.note {
                        Some(note) => {
                            text(ui, note);
                        }
                        None => {
                            let mut on = e.enabled;
                            let label = if on { "Enabled" } else { "Disabled" };
                            let hint = match e.kind {
                                Kind::App => "Writes a personal override to ~/.config/autostart",
                                Kind::UserService => "Takes effect at next login; doesn't start or stop it now",
                                Kind::SystemService => {
                                    "Takes effect at next boot; doesn't start or stop it now. Asks for your password."
                                }
                            };
                            if ui
                                .add_enabled(!busy, egui::Checkbox::new(&mut on, label))
                                .on_hover_text(hint)
                                .changed()
                            {
                                toggle = Some(Action::Toggle(e.target.clone(), on));
                            }
                        }
                    });
                    row.col(|ui| {
                        text(ui, e.state.as_deref().unwrap_or("—"));
                    });
                    row.col(|ui| {
                        text(ui, &e.detail).on_hover_text(&e.detail);
                    });
                    row.col(|ui| {
                        text(ui, &e.source);
                    });
                });
            });
    });
    toggle
}

fn set_enabled(target: &Target, enable: bool) -> Result<(), String> {
    match target {
        Target::App { file, source } => config_home()
            .ok_or_else(|| std::io::Error::other("no home directory"))
            .and_then(|home| set_app_enabled(&home.join("autostart"), file, source, enable))
            .map_err(|e| format!("Couldn't update {file}: {e}")),
        Target::Service { unit, system } => {
            systemd::set_enabled(unit, *system, enable).map_err(|e| {
                format!(
                    "Couldn't {} {unit}: {e}",
                    if enable { "enable" } else { "disable" }
                )
            })
        }
    }
}

/// Never edits system files: like KDE's own settings, copies the entry into the user's
/// autostart folder `dir` (or edits the copy already there) and sets `Hidden`.
fn set_app_enabled(dir: &Path, file: &str, source: &Path, enable: bool) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(file);
    let current = fs::read_to_string(if target.exists() { &target } else { source })?;
    let mut text = set_desktop_key(&current, "Hidden", if enable { "false" } else { "true" });
    // Either key disables an entry, so enabling has to clear both.
    if enable && desktop_entry(&text).get("X-GNOME-Autostart-enabled") == Some(&"false") {
        text = set_desktop_key(&text, "X-GNOME-Autostart-enabled", "true");
    }
    // Write then rename, so a crash never leaves a half-written file behind.
    let tmp = dir.join(format!(".{file}.mi-tasker-tmp"));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &target)
}

fn config_home() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

/// XDG autostart entries; a user file overrides the system one with the same file name.
fn autostart_apps() -> Vec<Entry> {
    let config_dirs = env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into());
    // Lowest priority first, so later directories replace earlier entries.
    let mut dirs: Vec<PathBuf> = config_dirs
        .split(':')
        .rev()
        .map(|d| PathBuf::from(d).join("autostart"))
        .collect();
    dirs.extend(config_home().map(|h| h.join("autostart")));

    let mut by_file: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in dirs {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".desktop") {
                by_file.insert(name, entry.path());
            }
        }
    }
    let desktops: Vec<String> = env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .map(str::to_owned)
        .collect();

    by_file
        .into_iter()
        .filter_map(|(file, path)| {
            let text = fs::read_to_string(&path).ok()?;
            let keys = desktop_entry(&text);
            let (enabled, note) = autostart_status(&keys, &desktops);
            Some(Entry {
                name: keys
                    .get("Name")
                    .map_or(file.trim_end_matches(".desktop"), |n| n)
                    .to_owned(),
                kind: Kind::App,
                enabled,
                note,
                state: None,
                detail: keys
                    .get("Exec")
                    .map_or_else(String::new, |e| strip_field_codes(e)),
                source: path.to_string_lossy().into_owned(),
                target: Target::App { file, source: path },
            })
        })
        .collect()
}

/// Keys of the `[Desktop Entry]` group only (later groups are actions like steam's "Store").
/// Localized keys (`Name[de]`) are skipped.
fn desktop_entry(text: &str) -> HashMap<&str, &str> {
    let mut in_entry = false;
    let mut keys = HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry
            && let Some((k, v)) = line.split_once('=')
            && !k.contains('[')
        {
            keys.entry(k.trim()).or_insert(v.trim());
        }
    }
    keys
}

/// Sets `key=value` in the `[Desktop Entry]` group, replacing it if present, else adding it at
/// the end of that group. Everything else is kept as it was.
fn set_desktop_key(text: &str, key: &str, value: &str) -> String {
    let line_for = format!("{key}={value}\n");
    let (mut out, mut in_entry, mut done) = (
        String::with_capacity(text.len() + line_for.len()),
        false,
        false,
    );
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_entry && !done {
                out.push_str(&line_for);
                done = true;
            }
            in_entry = trimmed == "[Desktop Entry]";
        } else if in_entry
            && trimmed
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == key)
        {
            if !done {
                out.push_str(&line_for);
                done = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !done {
        if !in_entry {
            out.push_str("[Desktop Entry]\n");
        }
        out.push_str(&line_for);
    }
    out
}

/// (enabled, why it won't run on this desktop), by the rules systemd-xdg-autostart-generator
/// applies at login.
fn autostart_status(keys: &HashMap<&str, &str>, desktops: &[String]) -> (bool, Option<String>) {
    let list = |k: &str| {
        keys.get(k)
            .map(|v| v.split(';').filter(|s| !s.is_empty()).collect::<Vec<_>>())
    };
    let is_here = |d: &&str| desktops.iter().any(|c| c == d);
    let enabled = keys.get("Hidden") != Some(&"true")
        && keys.get("X-GNOME-Autostart-enabled") != Some(&"false");
    let elsewhere = list("OnlyShowIn").is_some_and(|only| !only.iter().any(is_here))
        || list("NotShowIn").is_some_and(|not| not.iter().any(is_here));
    let here = desktops.first().map_or("this desktop", String::as_str);
    (enabled, elsewhere.then(|| format!("Not for {here}")))
}

/// Drops `%U`, `%f`… placeholders that the launcher fills in.
fn strip_field_codes(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|w| !(w.len() == 2 && w.starts_with('%')))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Services that can be switched on or off for boot/login: unit files that are enabled or
/// disabled (not static, masked or transient ones).
fn services(system: bool) -> Vec<Entry> {
    systemd::services(system)
        .into_iter()
        .filter(|s| matches!(s.file_state.as_deref(), Some("enabled" | "disabled")))
        .map(|s| Entry {
            name: s.name().to_owned(),
            kind: if system {
                Kind::SystemService
            } else {
                Kind::UserService
            },
            enabled: s.file_state.as_deref() == Some("enabled"),
            note: None,
            state: s.loaded.then(|| format!("{} ({})", s.active, s.sub)),
            detail: s.description,
            source: s.file.unwrap_or_default(),
            target: Target::Service {
                unit: s.unit,
                system,
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        name: &str,
        kind: Kind,
        enabled: bool,
        note: Option<&str>,
        state: Option<&str>,
    ) -> Entry {
        Entry {
            name: name.into(),
            kind,
            enabled,
            note: note.map(Into::into),
            state: state.map(Into::into),
            detail: format!("/usr/bin/{name}"),
            source: format!("/etc/xdg/autostart/{name}.desktop"),
            target: Target::Service {
                unit: name.into(),
                system: true,
            },
        }
    }

    #[test]
    fn startup_sorting_and_search() {
        let list = [
            entry(
                "delta",
                Kind::SystemService,
                true,
                None,
                Some("active (running)"),
            ),
            entry("alpha", Kind::App, false, None, None),
            entry("Charlie", Kind::App, true, Some("Not for KDE"), None),
            entry(
                "bravo",
                Kind::UserService,
                true,
                None,
                Some("inactive (dead)"),
            ),
        ];
        let mut rows: Vec<&Entry> = list.iter().collect();
        let names = |rows: &[&Entry]| rows.iter().map(|e| &e.name[..1]).collect::<String>();

        sort(&mut rows, SortBy::Type, false);
        assert_eq!(
            names(&rows),
            "aCbd",
            "apps, user services, system services; then by name"
        );
        sort(&mut rows, SortBy::Starts, false);
        assert_eq!(
            names(&rows),
            "bdaC",
            "starting, switched off, other desktops"
        );
        sort(&mut rows, SortBy::State, false);
        assert_eq!(names(&rows), "dbaC", "rows without a state last");
        sort(&mut rows, SortBy::Name, true);
        assert_eq!(names(&rows), "dCba", "case-insensitive, reversed");

        assert!(matches(&list[2], "charl"));
        assert!(matches(&list[0], "/usr/bin/del"), "command");
        assert!(matches(&list[1], "autostart/alpha"), "file");
        assert!(!matches(&list[1], "bravo"));
    }

    const STEAM: &str = "[Desktop Entry]\nName=Steam\nName[de]=Dampf\nExec=/usr/bin/steam %U\n\
                         OnlyShowIn=KDE;GNOME;\n\n[Desktop Action Store]\nName=Store\nExec=/usr/bin/steam steam://store\n";

    #[test]
    fn reads_only_the_desktop_entry_group() {
        let keys = desktop_entry(STEAM);
        assert_eq!(
            keys["Name"], "Steam",
            "not the action's name or the German one"
        );
        assert_eq!(strip_field_codes(keys["Exec"]), "/usr/bin/steam");
    }

    #[test]
    fn autostart_status_follows_the_generator_rules() {
        let kde = vec!["KDE".to_owned()];
        let status = |text: &str| autostart_status(&desktop_entry(text), &kde);
        assert_eq!(status(STEAM), (true, None));
        assert_eq!(status("[Desktop Entry]\nHidden=true\n"), (false, None));
        assert_eq!(
            status("[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"),
            (false, None)
        );
        assert_eq!(
            status("[Desktop Entry]\nOnlyShowIn=GNOME;\n"),
            (true, Some("Not for KDE".into()))
        );
        assert_eq!(
            status("[Desktop Entry]\nNotShowIn=KDE;\n"),
            (true, Some("Not for KDE".into()))
        );
        assert_eq!(status("[Desktop Entry]\nHidden=false\n"), (true, None));
    }

    #[test]
    fn set_desktop_key_only_touches_the_entry_group() {
        // Added at the end of [Desktop Entry], before the actions, which keep their own lines.
        let hidden = set_desktop_key(STEAM, "Hidden", "true");
        assert!(
            hidden.find("Hidden=true").unwrap() < hidden.find("[Desktop Action Store]").unwrap()
        );
        assert_eq!(desktop_entry(&hidden)["Hidden"], "true");
        assert!(hidden.contains("Exec=/usr/bin/steam steam://store"));
        // Replaced in place, once.
        let shown = set_desktop_key(&hidden, "Hidden", "false");
        assert_eq!(shown.matches("Hidden=").count(), 1);
        assert_eq!(desktop_entry(&shown)["Hidden"], "false");
        // Entry group last, or missing entirely.
        assert_eq!(
            set_desktop_key("[Desktop Entry]\nName=X\n", "Hidden", "true"),
            "[Desktop Entry]\nName=X\nHidden=true\n"
        );
        assert_eq!(
            set_desktop_key("", "Hidden", "true"),
            "[Desktop Entry]\nHidden=true\n"
        );
    }

    #[test]
    fn app_toggle_writes_a_user_override_and_never_the_system_file() {
        let root = std::env::temp_dir().join(format!("mi-tasker-autostart-{}", std::process::id()));
        let (system, autostart) = (root.join("system.desktop"), root.join("autostart"));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            &system,
            "[Desktop Entry]\nName=Demo\nExec=demo\nX-GNOME-Autostart-enabled=false\n",
        )
        .unwrap();

        set_app_enabled(&autostart, "demo.desktop", &system, false).unwrap();
        let user = autostart.join("demo.desktop");
        assert_eq!(
            desktop_entry(&fs::read_to_string(&user).unwrap())["Hidden"],
            "true"
        );
        set_app_enabled(&autostart, "demo.desktop", &system, true).unwrap();
        let text = fs::read_to_string(&user).unwrap();
        assert_eq!(
            autostart_status(&desktop_entry(&text), &[]),
            (true, None),
            "both disabling keys cleared"
        );
        assert!(
            fs::read_to_string(&system)
                .unwrap()
                .contains("X-GNOME-Autostart-enabled=false"),
            "system file untouched"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
