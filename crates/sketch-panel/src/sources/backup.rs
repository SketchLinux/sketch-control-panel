//! Backup: restic jobs from systemd (state, timers, journal history) and local
//! ZFS snapshots read from each dataset's `.zfs/snapshot` directory.

use std::collections::BTreeMap;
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
}

#[derive(Debug, Clone, Default)]
pub struct Dataset {
    pub mountpoint: String,
    /// Snapshot times in seconds since the epoch, oldest first.
    pub snaps: Vec<i64>,
    pub manual: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Backup {
    pub jobs: Vec<Job>,
    pub datasets: Vec<Dataset>,
    pub error: Option<String>,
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

pub async fn read_state() -> Backup {
    let mut b = Backup {
        datasets: tokio::task::spawn_blocking(datasets)
            .await
            .unwrap_or_default(),
        ..Default::default()
    };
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
