//! systemd over D-Bus (system and user managers): listing services and changing them.

use std::collections::HashMap;
use std::fs;
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, Proxy};
use zbus::proxy::MethodFlags;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const DEST: &str = "org.freedesktop.systemd1";

pub struct Service {
    /// e.g. `bluetooth.service`.
    pub unit: String,
    pub system: bool,
    pub description: String,
    /// Loaded into systemd right now; units that never ran this boot aren't.
    pub loaded: bool,
    /// `active`, `inactive`, `failed`, `activating`…
    pub active: String,
    /// `running`, `exited`, `dead`…
    pub sub: String,
    /// `enabled`, `disabled`, `static`, `masked`…; None for units without a file (transient).
    pub file_state: Option<String>,
    pub file: Option<String>,
    pub main_pid: Option<u32>,
}

impl Service {
    pub fn name(&self) -> &str {
        self.unit.trim_end_matches(".service")
    }

    pub fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "activating" | "reloading")
    }
}

fn manager(conn: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(
        conn,
        DEST,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
}

fn connect(system: bool) -> zbus::Result<Connection> {
    if system {
        Connection::system()
    } else {
        Connection::session()
    }
}

/// All services of one manager: loaded units merged with unit files on disk. Bare templates
/// (`getty@.service`) are left out; they can't run themselves, their instances are listed.
/// Empty if that systemd isn't reachable.
pub fn services(system: bool) -> Vec<Service> {
    type Unit = (
        String,
        String,
        String,
        String,
        String,
        String,
        OwnedObjectPath,
        u32,
        String,
        OwnedObjectPath,
    );
    let Ok(conn) = connect(system) else {
        return vec![];
    };
    let Ok(manager) = manager(&conn) else {
        return vec![];
    };
    let files: HashMap<String, (String, String)> = manager
        .call::<_, _, Vec<(String, String)>>(
            "ListUnitFilesByPatterns",
            &(Vec::<&str>::new(), vec!["*.service"]),
        )
        .unwrap_or_default()
        .into_iter()
        .map(|(path, state)| {
            (
                path.rsplit('/').next().unwrap_or(&path).to_owned(),
                (path, state),
            )
        })
        .collect();
    let units: Vec<Unit> = manager
        .call(
            "ListUnitsByPatterns",
            &(Vec::<&str>::new(), vec!["*.service"]),
        )
        .unwrap_or_default();

    let mut list: Vec<Service> = Vec::with_capacity(files.len().max(units.len()));
    let mut seen = std::collections::HashSet::new();
    for (unit, description, load, active, sub, _, path, ..) in units {
        // "not-found" units are references to services that aren't installed.
        if load == "not-found" {
            continue;
        }
        let main_pid = (active == "active" || active == "reloading")
            .then(|| property::<u32>(&conn, &path, "org.freedesktop.systemd1.Service", "MainPID"))
            .flatten()
            .filter(|&pid| pid != 0);
        // Instances (getty@tty1) share their template's file.
        let file = files.get(&unit).or_else(|| files.get(&template_of(&unit)));
        seen.insert(unit.clone());
        list.push(Service {
            file_state: file.map(|f| f.1.clone()),
            file: file.map(|f| f.0.clone()),
            unit,
            system,
            description,
            loaded: true,
            active,
            sub,
            main_pid,
        });
    }
    for (unit, (path, state)) in files {
        if seen.contains(&unit) || unit.contains("@.") {
            continue;
        }
        list.push(Service {
            description: unit_file_description(&path),
            unit,
            system,
            loaded: false,
            active: "inactive".into(),
            sub: "dead".into(),
            file_state: Some(state),
            file: Some(path),
            main_pid: None,
        });
    }
    list.sort_by_key(|s| s.unit.to_lowercase());
    list
}

/// `getty@tty1.service` -> `getty@.service`.
fn template_of(unit: &str) -> String {
    match (unit.split_once('@'), unit.rsplit_once('.')) {
        (Some((prefix, _)), Some((_, suffix))) => format!("{prefix}@.{suffix}"),
        _ => unit.to_owned(),
    }
}

/// `Description=` from the unit file itself, for units systemd hasn't loaded.
fn unit_file_description(path: &str) -> String {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("Description=").map(|d| d.trim().to_owned()))
        })
        .unwrap_or_default()
}

fn property<T: TryFrom<OwnedValue>>(
    conn: &Connection,
    path: &OwnedObjectPath,
    iface: &str,
    name: &str,
) -> Option<T> {
    let reply = conn
        .call_method(
            Some(DEST),
            path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, name),
        )
        .ok()?;
    T::try_from(reply.body().deserialize::<OwnedValue>().ok()?).ok()
}

/// System changes need admin rights; this flag lets polkit ask for the password.
const ASK: MethodFlags = MethodFlags::AllowInteractiveAuth;

/// What `systemctl enable/disable` does: change the install symlinks, then reload systemd.
pub fn set_enabled(unit: &str, system: bool, enable: bool) -> zbus::Result<()> {
    let conn = connect(system)?;
    let manager = manager(&conn)?;
    type Changes = Vec<(String, String, String)>;
    if enable {
        manager.call_with_flags::<_, _, (bool, Changes)>(
            "EnableUnitFiles",
            ASK.into(),
            &(vec![unit], false, false),
        )?;
    } else {
        manager.call_with_flags::<_, _, Changes>(
            "DisableUnitFiles",
            ASK.into(),
            &(vec![unit], false),
        )?;
    }
    manager.call_with_flags::<_, _, ()>("Reload", ASK.into(), &())?;
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Verb {
    Start,
    Stop,
    Restart,
}

impl Verb {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
        }
    }
}

/// Starts, stops or restarts `unit` and waits (up to 30 s) for systemd to finish the job, so
/// the caller sees the outcome. A unit that ends up `failed` is reported as an error.
pub fn control(unit: &str, system: bool, verb: Verb) -> Result<(), String> {
    let fail = |e: zbus::Error| {
        format!(
            "Couldn't {} {unit}: {}",
            verb.label().to_lowercase(),
            error_text(&e)
        )
    };
    let conn = connect(system).map_err(fail)?;
    let manager = manager(&conn).map_err(fail)?;
    let method = match verb {
        Verb::Start => "StartUnit",
        Verb::Stop => "StopUnit",
        Verb::Restart => "RestartUnit",
    };
    let job: OwnedObjectPath = manager
        .call_with_flags(method, ASK.into(), &(unit, "replace"))
        .map_err(fail)?
        .ok_or_else(|| format!("Couldn't {} {unit}", verb.label().to_lowercase()))?;
    // The job object disappears once the job is done.
    let deadline = Instant::now() + Duration::from_secs(30);
    while property::<String>(&conn, &job, "org.freedesktop.systemd1.Job", "State").is_some() {
        if Instant::now() > deadline {
            return Err(format!("{unit} is taking long; check back with Refresh"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let state = manager
        .call::<_, _, OwnedObjectPath>("GetUnit", &(unit,))
        .ok()
        .and_then(|path| {
            property::<String>(&conn, &path, "org.freedesktop.systemd1.Unit", "ActiveState")
        });
    if state.as_deref() == Some("failed") {
        let user = if system { "" } else { "--user " };
        return Err(format!("{unit} failed; see: journalctl {user}-u {unit}"));
    }
    Ok(())
}

/// D-Bus errors carry a readable message; show that rather than the error name.
fn error_text(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(_, Some(message), _) => message.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_map_to_their_template() {
        assert_eq!(template_of("getty@tty1.service"), "getty@.service");
        assert_eq!(template_of("wireplumber.service"), "wireplumber.service");
    }
}
