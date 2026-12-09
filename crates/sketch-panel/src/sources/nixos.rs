//! NixOS: system generations, the running and booted system, flake input ages
//! (from the configuration's `flake.lock`), and failed systemd units.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use zbus::zvariant::OwnedObjectPath;

use super::{proxy, read};

#[derive(Debug, Clone, Default)]
pub struct Generation {
    pub number: u32,
    pub created: i64,
    pub version: String,
    pub kernel: String,
    pub current: bool,
    pub booted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Input {
    pub name: String,
    pub rev: String,
    pub last_modified: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Nixos {
    pub version: String,
    pub kernel_running: String,
    pub reboot_pending: bool,
    pub generations: Vec<Generation>,
    pub lock_path: Option<String>,
    pub inputs: Vec<Input>,
    pub failed_units: Vec<String>,
}

const PROFILES: &str = "/nix/var/nix/profiles";

/// `/nix/store/…-linux-cachyos-latest-lto-zen4-7.3.4/bzImage` → `7.3.4 (cachyos-latest-lto-zen4)`.
fn kernel_of(system: &Path) -> String {
    let Ok(k) = fs::read_link(system.join("kernel")) else {
        return String::new();
    };
    let dir = k
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = dir.split_once('-').map(|(_, r)| r).unwrap_or(&dir);
    match name.rsplit_once('-') {
        Some((flavor, ver)) if ver.chars().next().is_some_and(|c| c.is_ascii_digit()) => {
            let flavor = flavor.trim_start_matches("linux").trim_start_matches('-');
            if flavor.is_empty() {
                ver.to_owned()
            } else {
                format!("{ver} ({flavor})")
            }
        }
        _ => name.to_owned(),
    }
}

fn generations() -> Vec<Generation> {
    let current_link = fs::read_link(Path::new(PROFILES).join("system"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let booted = fs::canonicalize("/run/booted-system").ok();
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir(PROFILES) else {
        return out;
    };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(num) = name
            .strip_prefix("system-")
            .and_then(|r| r.strip_suffix("-link"))
        else {
            continue;
        };
        let Ok(number) = num.parse() else { continue };
        let path = e.path();
        let created = fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let target = fs::canonicalize(&path).ok();
        out.push(Generation {
            number,
            created,
            version: read(path.join("nixos-version")).unwrap_or_default(),
            kernel: kernel_of(&path),
            current: current_link.as_deref() == Some(name.as_str()),
            booted: target.is_some() && target == booted,
        });
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.number));
    out
}

fn lock_path() -> Option<PathBuf> {
    std::env::var("SKETCH_FLAKE_LOCK")
        .ok()
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("/etc/nixos/flake.lock")])
        .find(|p| p.exists())
}

fn inputs(path: &Path) -> Vec<Input> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let nodes = &v["nodes"];
    let root = v["root"].as_str().unwrap_or("root");
    let Some(map) = nodes[root]["inputs"].as_object() else {
        return Vec::new();
    };
    let mut out: Vec<Input> = map
        .iter()
        .filter_map(|(name, key)| {
            let node = &nodes[key.as_str()?];
            let locked = &node["locked"];
            Some(Input {
                name: name.clone(),
                rev: locked["rev"]
                    .as_str()
                    .map(|r| r.chars().take(7).collect())
                    .unwrap_or_default(),
                last_modified: locked["lastModified"].as_i64().unwrap_or(0),
            })
        })
        .collect();
    out.sort_by_key(|i| i.last_modified);
    out
}

async fn failed_units() -> Vec<String> {
    let Ok(m) = proxy(
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await
    else {
        return Vec::new();
    };
    type UnitRow = (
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
    m.call::<_, _, Vec<UnitRow>>("ListUnitsFiltered", &(vec!["failed"],))
        .await
        .map(|rows| rows.into_iter().map(|r| r.0).collect())
        .unwrap_or_default()
}

pub async fn read_state() -> Nixos {
    let (gens, lock) = tokio::task::spawn_blocking(|| {
        let lock = lock_path();
        (
            generations(),
            lock.map(|p| (p.to_string_lossy().into_owned(), inputs(&p))),
        )
    })
    .await
    .unwrap_or_default();
    let cur_kernel = fs::canonicalize("/run/current-system/kernel").ok();
    let boot_kernel = fs::canonicalize("/run/booted-system/kernel").ok();
    let (lock_path, inputs) = lock.map(|(p, i)| (Some(p), i)).unwrap_or_default();
    Nixos {
        version: read("/run/current-system/nixos-version").unwrap_or_default(),
        kernel_running: read("/proc/sys/kernel/osrelease").unwrap_or_default(),
        reboot_pending: cur_kernel.is_some() && boot_kernel.is_some() && cur_kernel != boot_kernel,
        generations: gens,
        lock_path,
        inputs,
        failed_units: failed_units().await,
    }
}
