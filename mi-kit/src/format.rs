//! Showing numbers, times and owners the same way in every app.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Binary units with short labels (GB = GiB); under 1 KB in bytes.
pub fn format_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

/// Local wall-clock time: `14:32:05` for today, else `2026-12-14 09:12`.
pub fn local_time(unix: u64) -> String {
    let local = |t: u64| {
        let t = t as libc::time_t;
        // SAFETY: localtime_r only reads `t` and writes the `tm` we own; a zeroed tm is a valid
        // starting value. It returns null on failure, which we check.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            (!libc::localtime_r(&t, &mut tm).is_null()).then_some(tm)
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match (local(unix), local(now)) {
        (Some(t), Some(n)) if (t.tm_year, t.tm_yday) == (n.tm_year, n.tm_yday) => {
            format!("{:02}:{:02}:{:02}", t.tm_hour, t.tm_min, t.tm_sec)
        }
        (Some(t), _) => format!(
            "{}-{:02}-{:02} {:02}:{:02}",
            t.tm_year + 1900,
            t.tm_mon + 1,
            t.tm_mday,
            t.tm_hour,
            t.tm_min
        ),
        _ => "—".to_owned(),
    }
}

/// uid -> login name from /etc/passwd. shortcut: misses LDAP/sssd users, which show as numeric uids.
pub fn read_users() -> HashMap<u32, Arc<str>> {
    std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?;
            let uid = f.nth(1)?.parse().ok()?;
            Some((uid, name.into()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_in_binary_units() {
        let sizes = [0, 512, 1536, 5 << 20, 3 << 30].map(format_bytes);
        assert_eq!(sizes, ["0 B", "512 B", "1 KB", "5.0 MB", "3.0 GB"]);
    }
}
