//! Readers (and the few writers) behind the Scheduler, Power, Backup, VPN,
//! Hardware and NixOS sheets. Readers never need root; writers go through
//! D-Bus/polkit or the validated `sketch-power` helper.

pub mod backup;
pub mod backup_ops;
pub mod hardware;
pub mod hostnix;
pub mod nixos;
pub mod portal;
pub mod power;
pub mod sched;
pub mod vpn;
pub mod wgconf;

use std::fs;
use std::path::Path;

use tokio::sync::OnceCell;

static SYSTEM_BUS: OnceCell<Option<zbus::Connection>> = OnceCell::const_new();

/// Shared connection to the system bus, or `None` when it is unreachable.
pub async fn system_bus() -> Option<zbus::Connection> {
    SYSTEM_BUS
        .get_or_init(|| async { zbus::Connection::system().await.ok() })
        .await
        .clone()
}

pub async fn proxy(
    dest: &'static str,
    path: &str,
    iface: &'static str,
) -> Result<zbus::Proxy<'static>, String> {
    let conn = system_bus().await.ok_or("system bus unavailable")?;
    zbus::Proxy::new_owned(conn, dest, path.to_owned(), iface)
        .await
        .map_err(|e| e.to_string())
}

/// Reads a small sysfs/procfs file and trims it.
pub fn read(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub fn read_u64(path: impl AsRef<Path>) -> Option<u64> {
    read(path)?.parse().ok()
}

/// Turns a D-Bus or I/O error into a short line for the sheet's notes.
pub fn short_err(e: impl std::fmt::Display) -> String {
    let s = e.to_string();
    let s = s.rsplit(": ").next().unwrap_or(&s).to_owned();
    s.chars().take(90).collect()
}
