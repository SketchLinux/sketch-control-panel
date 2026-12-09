//! Backup: restic jobs from systemd (state, timers, journal history), local
//! ZFS snapshots read from each dataset's `.zfs/snapshot` directory, and what
//! the Backup sheet needs to change retention or add a target.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use zbus::zvariant::OwnedObjectPath;

use super::{proxy, short_err};

#[derive(Debug, Clone, Default)]
pub struct Run {
    pub started_us: u64,
    pub ended_us: Option<u64>,
    pub ok: Option<bool>,
    pub added: Option<String>,
    pub snapshot: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Job {
    /// Target name (`restic-backups-<name>.service`).
    pub name: String,
    pub unit: String,
    /// Short remote label such as `protondrive` or `sftp`, from the module.
    pub remote: String,
    pub preset: String,
    /// `zfs`, `paths`, or empty when the module did not describe the target.
    pub source: String,
    pub active: String,
    pub result: String,
    pub next_us: u64,
    pub last_us: u64,
    pub runs: Vec<Run>,
    /// `restic forget` flags from the module, such as `--keep-daily 7`.
    pub keep: Vec<String>,
}

/// Copies kept per interval: hourly, daily, weekly for local snapshots;
/// daily, weekly, monthly for a remote.
pub type Counts = [u32; 3];

#[derive(Debug, Clone, Default)]
pub struct Dataset {
    /// ZFS dataset name, when `zfs list` could tell.
    pub name: String,
    pub mountpoint: String,
    /// Space only the snapshots hold.
    pub snap_bytes: Option<u64>,
    /// Snapshot times in seconds since the epoch, oldest first.
    pub snaps: Vec<i64>,
    pub manual: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Backup {
    pub jobs: Vec<Job>,
    pub datasets: Vec<Dataset>,
    pub error: Option<String>,
    /// zrepl's retention grid in effect, when it could be read.
    pub local_keep: Option<Counts>,
    pub host: Host,
}

#[derive(Debug, Clone, Default)]
pub struct Host {
    pub name: String,
    /// The configuration flake, the directory of the flake.lock the NixOS
    /// sheet reads.
    pub flake: Option<PathBuf>,
    pub usb_unlock: bool,
    pub tpm2: bool,
}

pub fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

const SD: &str = "org.freedesktop.systemd1";

/// One target as described by the NixOS module in `/etc/sketch/backup.json`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct Target {
    name: String,
    unit: String,
    #[serde(default)]
    remote: String,
    #[serde(default)]
    preset: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    keep: Vec<String>,
}

#[derive(serde::Deserialize)]
struct Manifest {
    targets: Vec<Target>,
}

fn from_unit(unit: String) -> Target {
    let name = unit
        .trim_start_matches("restic-backups-")
        .trim_end_matches(".service")
        .to_owned();
    Target {
        remote: name.clone(),
        name,
        unit,
        ..Default::default()
    }
}

/// Targets from the module's manifest, else every `restic-backups-*` unit.
async fn units() -> Result<Vec<Target>, String> {
    let path = std::env::var("SKETCH_BACKUP_MANIFEST")
        .unwrap_or_else(|_| "/etc/sketch/backup.json".into());
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(m) = serde_json::from_str::<Manifest>(&text)
    {
        return Ok(m.targets);
    }
    let m = proxy(
        SD,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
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
    let rows: Vec<UnitRow> = m
        .call(
            "ListUnitsByPatterns",
            &(Vec::<String>::new(), vec!["restic-backups-*.service"]),
        )
        .await
        .map_err(short_err)?;
    let mut names: Vec<String> = rows
        .into_iter()
        .map(|r| r.0)
        .filter(|n| !n.contains("-watchdog"))
        .collect();
    names.sort();
    names.dedup();
    Ok(names.into_iter().map(from_unit).collect())
}

async fn job(t: &Target) -> Result<Job, String> {
    let unit = t.unit.as_str();
    let m = proxy(
        SD,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    let path: OwnedObjectPath = m.call("LoadUnit", &(unit,)).await.map_err(short_err)?;
    let u = proxy(SD, path.as_str(), "org.freedesktop.systemd1.Unit").await?;
    let s = proxy(SD, path.as_str(), "org.freedesktop.systemd1.Service").await?;
    let mut j = Job {
        name: t.name.clone(),
        unit: unit.to_owned(),
        remote: t.remote.clone(),
        preset: t.preset.clone(),
        source: t.source.clone(),
        keep: t.keep.clone(),
        active: u.get_property("ActiveState").await.unwrap_or_default(),
        result: s.get_property("Result").await.unwrap_or_default(),
        ..Default::default()
    };
    let timer = unit.replace(".service", ".timer");
    if let Ok(tp) = m
        .call::<_, _, OwnedObjectPath>("LoadUnit", &(timer.as_str(),))
        .await
        && let Ok(t) = proxy(SD, tp.as_str(), "org.freedesktop.systemd1.Timer").await
    {
        j.next_us = t.get_property("NextElapseUSecRealtime").await.unwrap_or(0);
        j.last_us = t.get_property("LastTriggerUSec").await.unwrap_or(0);
    }
    j.runs = history(unit).await;
    Ok(j)
}

/// Past runs from the journal, newest first, grouped by invocation.
async fn history(unit: &str) -> Vec<Run> {
    let out = tokio::process::Command::new("journalctl")
        .args(["--no-pager", "-o", "json", "--since", "-90d", "-u", unit])
        .args(["--output-fields=MESSAGE,INVOCATION_ID,_SYSTEMD_INVOCATION_ID,__REALTIME_TIMESTAMP"])
        .args([
            "-g",
            "Starting|Finished|Failed|Added to the repository|snapshot [0-9a-f]+ saved",
        ])
        .output()
        .await;
    let Ok(out) = out else { return Vec::new() };
    let mut runs: BTreeMap<String, Run> = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let msg = v["MESSAGE"].as_str().unwrap_or_default();
        let id = v["INVOCATION_ID"]
            .as_str()
            .or_else(|| v["_SYSTEMD_INVOCATION_ID"].as_str())
            .unwrap_or_default()
            .to_owned();
        if id.is_empty() {
            continue;
        }
        let ts: u64 = v["__REALTIME_TIMESTAMP"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let r = runs.entry(id).or_default();
        if r.started_us == 0 || ts < r.started_us {
            r.started_us = ts;
        }
        if msg.starts_with("Finished") || msg.contains("Deactivated successfully") {
            r.ended_us = Some(ts);
            r.ok = Some(true);
        } else if msg.contains("Failed") || msg.contains("failed") {
            r.ended_us = Some(ts);
            r.ok = Some(false);
        } else if let Some(rest) = msg.strip_prefix("Added to the repository: ") {
            r.added = rest.split(" (").next().map(str::to_owned);
        } else if let Some(rest) = msg.strip_prefix("snapshot ") {
            r.snapshot = rest.split_whitespace().next().map(str::to_owned);
        }
    }
    let mut v: Vec<Run> = runs.into_values().filter(|r| r.started_us > 0).collect();
    v.sort_by_key(|r| std::cmp::Reverse(r.started_us));
    v.truncate(12);
    v
}

/// zrepl-style names carry the UTC time: `zrepl_20261209_012451_000`.
fn snap_time(name: &str) -> Option<i64> {
    let mut parts = name.rsplitn(4, '_');
    let _ms = parts.next()?;
    let hms = parts.next()?;
    let ymd = parts.next()?;
    if ymd.len() != 8 || hms.len() != 6 {
        return None;
    }
    let s = format!(
        "{}-{}-{}T{}:{}:{}Z",
        &ymd[0..4],
        &ymd[4..6],
        &ymd[6..8],
        &hms[0..2],
        &hms[2..4],
        &hms[4..6]
    );
    s.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

fn datasets() -> Vec<Dataset> {
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut out = Vec::new();
    for line in mounts.lines() {
        let mut f = line.split_whitespace();
        let (Some(_src), Some(mp), Some(fs)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if fs != "zfs" || mp.contains("/.zfs/") {
            continue;
        }
        let Ok(dir) = std::fs::read_dir(format!("{mp}/.zfs/snapshot")) else {
            continue;
        };
        let mut d = Dataset {
            mountpoint: mp.to_owned(),
            ..Default::default()
        };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            match snap_time(&name) {
                Some(t) => d.snaps.push(t),
                None => d.manual += 1,
            }
        }
        if d.snaps.is_empty() && d.manual == 0 {
            continue;
        }
        d.snaps.sort_unstable();
        out.push(d);
    }
    out.sort_by(|a, b| a.mountpoint.cmp(&b.mountpoint));
    out.dedup_by(|a, b| a.mountpoint == b.mountpoint);
    out
}

/// Reads zrepl's pruning grid, `1x1h(keep=all) | 24x1h | 14x1d | 8x7d`, as
/// hourly, daily and weekly counts. An interval the grid leaves out is 0.
pub fn parse_grid(config: &str) -> Option<Counts> {
    let value = config
        .lines()
        .find_map(|l| {
            l.trim_start()
                .trim_start_matches("- ")
                .strip_prefix("grid:")
        })?
        .trim();
    let value = value.trim_matches(|c| c == '"' || c == '\'');
    let mut out = [0; 3];
    for term in value.split('|').map(str::trim) {
        if term.contains("keep=all") {
            continue;
        }
        let (n, every) = term.split_once('x')?;
        let slot = match every {
            "1h" => 0,
            "1d" | "24h" => 1,
            "7d" | "1w" => 2,
            _ => return None,
        };
        out[slot] = n.parse().ok()?;
    }
    Some(out)
}

/// Daily, weekly and monthly counts in `restic forget` flags; `--keep-within
/// <n>d` counts as daily copies.
pub fn remote_counts(flags: &[String]) -> Counts {
    let words: Vec<&str> = flags.iter().flat_map(|f| f.split_whitespace()).collect();
    let mut out = [0; 3];
    for w in words.windows(2) {
        let n = || w[1].parse::<u32>().ok();
        match w[0] {
            "--keep-daily" => out[0] = n().unwrap_or(0).max(out[0]),
            "--keep-weekly" => out[1] = n().unwrap_or(0),
            "--keep-monthly" => out[2] = n().unwrap_or(0),
            "--keep-within" => {
                if let Some(d) = w[1].strip_suffix('d').and_then(|d| d.parse::<u32>().ok()) {
                    out[0] = out[0].max(d);
                }
            }
            _ => {}
        }
    }
    out
}

pub fn flake_dir() -> PathBuf {
    std::env::var("SKETCH_FLAKE_LOCK")
        .ok()
        .and_then(|p| PathBuf::from(p).parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/etc/nixos"))
}

fn host() -> Host {
    let manifest: serde_json::Value = std::fs::read_to_string("/etc/sketch/panel.json")
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let flake = flake_dir();
    Host {
        name: super::read("/proc/sys/kernel/hostname").unwrap_or_default(),
        flake: flake.join("flake.nix").exists().then_some(flake),
        usb_unlock: manifest["usbUnlock"].as_bool().unwrap_or(false),
        tpm2: super::read("/sys/class/tpm/tpm0/tpm_version_major").as_deref() == Some("2"),
    }
}

/// Path of a system tool, for user services whose PATH may be short.
pub fn system_tool(name: &str) -> PathBuf {
    let p = PathBuf::from("/run/current-system/sw/bin").join(name);
    if p.exists() { p } else { PathBuf::from(name) }
}

/// `(dataset, mountpoint, bytes held by snapshots)` for every ZFS filesystem.
async fn zfs_usage() -> Vec<(String, String, u64)> {
    let out = tokio::process::Command::new(system_tool("zfs"))
        .args(["list", "-H", "-p", "-t", "filesystem"])
        .args(["-o", "name,mountpoint,usedbysnapshots"])
        .output()
        .await;
    let Ok(out) = out else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (n, m, u) = (f.next()?, f.next()?, f.next()?);
            Some((n.to_owned(), m.to_owned(), u.parse().ok()?))
        })
        .collect()
}

pub async fn read_state() -> Backup {
    let mut b = Backup {
        datasets: tokio::task::spawn_blocking(datasets)
            .await
            .unwrap_or_default(),
        local_keep: std::fs::read_to_string("/etc/zrepl/zrepl.yml")
            .ok()
            .and_then(|t| parse_grid(&t)),
        host: host(),
        ..Default::default()
    };
    for (name, mp, used) in zfs_usage().await {
        if let Some(d) = b.datasets.iter_mut().find(|d| d.mountpoint == mp) {
            d.name = name;
            d.snap_bytes = Some(used);
        }
    }
    match units().await {
        Ok(us) => {
            for u in us {
                match job(&u).await {
                    Ok(j) => b.jobs.push(j),
                    Err(e) => b.error = Some(e),
                }
            }
        }
        Err(e) => b.error = Some(e),
    }
    b
}

pub async fn run_now(unit: String) -> Result<(), String> {
    let m = proxy(
        SD,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    m.call::<_, _, OwnedObjectPath>("StartUnit", &(unit.as_str(), "replace"))
        .await
        .map(|_| ())
        .map_err(short_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_zrepl_grid() {
        let yml = "jobs:\n- pruning:\n    keep:\n    - grid: 1x1h(keep=all) | 24x1h | 14x1d | 8x7d\n      regex: ^zrepl_\n";
        assert_eq!(parse_grid(yml), Some([24, 14, 8]));
        assert_eq!(
            parse_grid("  grid: '1x1h(keep=all) | 3x1d'"),
            Some([0, 3, 0])
        );
        assert_eq!(parse_grid("grid: 2x5m"), None);
        assert_eq!(parse_grid("nothing"), None);
    }

    #[test]
    fn reads_remote_flags() {
        let f = |v: &[&str]| remote_counts(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            f(&["--keep-within 14d", "--keep-weekly 8", "--keep-monthly 6"]),
            [14, 8, 6]
        );
        assert_eq!(f(&["--keep-daily", "7", "--keep-weekly 4"]), [7, 4, 0]);
    }
}
