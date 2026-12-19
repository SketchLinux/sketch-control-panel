//! Runtime directory, Wayland/`niri` socket discovery, and binary lookup.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::GUI_BIN_NAME;

/// Discovered desktop session environment variables.
#[derive(Debug, Clone)]
pub struct DesktopEnv {
    pub runtime_dir: PathBuf,
    pub wayland_display: Option<String>,
    pub niri_socket: Option<PathBuf>,
}

/// Resolves `$XDG_RUNTIME_DIR`, falling back to `/run/user/<uid>`.
pub fn runtime_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let uid = nix::unistd::Uid::current().as_raw();
    PathBuf::from(format!("/run/user/{uid}"))
}

/// Default Unix socket path for the `sketch-control-panel` daemon.
pub fn default_socket_path() -> PathBuf {
    if let Some(sock) = std::env::var_os("SKETCH_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(sock);
    }
    runtime_dir()
        .join("sketch-control-panel")
        .join("daemon.sock")
}

/// Locates `sketch-control-panel` via `$SKETCH_GUI_BIN`, sibling of `current_exe()`, or `$PATH`.
pub fn find_gui_binary() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("SKETCH_GUI_BIN").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(custom);
        if is_executable(&p) {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(GUI_BIN_NAME);
            if is_executable(&sibling) {
                return Some(sibling);
            }
        }
        if let Ok(canon) = fs::canonicalize(&exe)
            && let Some(dir) = canon.parent()
        {
            let sibling = dir.join(GUI_BIN_NAME);
            if is_executable(&sibling) {
                return Some(sibling);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(GUI_BIN_NAME))
        .find(|p| is_executable(p))
}

/// Searches `$PATH` for an executable file named `name`.
pub fn find_program_on_path(name: &str) -> Option<PathBuf> {
    find_program_in(name, &std::env::var_os("PATH")?)
}

/// Searches the `PATH`-style list `path` for an executable file named `name`.
pub fn find_program_in(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

/// Reads the environment of the user's graphical session from the systemd user
/// manager. The session start imports the login environment there, so this is
/// what desktop programs get, also when this process runs as a service with a
/// minimal `PATH`. Returns `None` when there is no user manager to ask.
pub async fn session_environment() -> Option<Vec<(String, String)>> {
    let busctl = find_program_on_path("busctl").or_else(|| {
        option_env!("SKETCH_COMPILED_BUSCTL")
            .map(PathBuf::from)
            .filter(|p| is_executable(p))
    })?;
    let query = tokio::process::Command::new(busctl)
        .args([
            "--user",
            "--json=short",
            "get-property",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "Environment",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(2), query)
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_manager_environment(&out.stdout)
}

fn parse_manager_environment(json: &[u8]) -> Option<Vec<(String, String)>> {
    #[derive(serde::Deserialize)]
    struct Property {
        data: Vec<String>,
    }
    let prop: Property = serde_json::from_slice(json).ok()?;
    Some(
        prop.data
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .filter(|(key, _)| !key.is_empty())
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

/// Discovers `WAYLAND_DISPLAY` and `NIRI_SOCKET` even when spawned with a sanitized environment.
pub fn discover_desktop_env() -> DesktopEnv {
    let run_dir = runtime_dir();

    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| find_wayland_display(&run_dir));

    let niri_socket = std::env::var_os("NIRI_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| is_socket(p))
        .or_else(|| find_niri_socket(&run_dir, wayland_display.as_deref()));

    DesktopEnv {
        runtime_dir: run_dir,
        wayland_display,
        niri_socket,
    }
}

fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

fn find_wayland_display(run_dir: &Path) -> Option<String> {
    let mut candidates: Vec<String> = fs::read_dir(run_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with("wayland-") && !name.ends_with(".lock") && is_socket(&entry.path())
            {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn niri_socket_pid_alive(sock_name: &str) -> bool {
    // Expected format: `niri.<wayland_display>.<pid>.sock`
    let Some(stem) = sock_name.strip_suffix(".sock") else {
        return false;
    };
    let Some((_, pid_str)) = stem.rsplit_once('.') else {
        return true;
    };
    let Ok(pid) = pid_str.parse::<i32>() else {
        return true;
    };
    if pid <= 0 {
        return false;
    }
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

fn find_niri_socket(run_dir: &Path, wayland_display: Option<&str>) -> Option<PathBuf> {
    let mut sockets: Vec<PathBuf> = fs::read_dir(run_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with("niri.")
                && name.ends_with(".sock")
                && is_socket(&entry.path())
                && niri_socket_pid_alive(&name)
            {
                Some(entry.path())
            } else {
                None
            }
        })
        .collect();
    sockets.sort();
    if let Some(wl) = wayland_display {
        let wl_name = Path::new(wl)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(wl);
        let needle = format!("niri.{wl_name}.");
        if let Some(matched) = sockets.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&needle))
        }) {
            return Some(matched.clone());
        }
        return None;
    }
    sockets.pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_user_manager_environment_property() {
        let json =
            br#"{"type":"as","data":["PATH=/a/bin:/b/bin","EDITOR=vi -u NONE","=bad","BARE"]}"#;
        assert_eq!(
            parse_manager_environment(json),
            Some(vec![
                ("PATH".to_owned(), "/a/bin:/b/bin".to_owned()),
                ("EDITOR".to_owned(), "vi -u NONE".to_owned()),
            ])
        );
        assert_eq!(parse_manager_environment(b"not json"), None);
    }
}
