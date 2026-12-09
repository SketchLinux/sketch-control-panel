//! Power: power-profiles-daemon, cpufreq policy files, and the UPower battery.
//! cpufreq writes go through the `sketch-power` helper under `pkexec`.

use std::collections::HashMap;
use std::path::PathBuf;

use zbus::zvariant::OwnedValue;

use super::{proxy, read, read_u64, short_err};

const CPUFREQ: &str = "/sys/devices/system/cpu/cpufreq";

#[derive(Debug, Clone, Default)]
pub struct Battery {
    pub percent: f64,
    /// UPower state: 1 charging, 2 discharging, 3 empty, 4 full, 5/6 pending.
    pub state: u32,
    pub time_to_empty: i64,
    pub time_to_full: i64,
    pub rate_w: f64,
    pub energy_wh: f64,
    pub energy_full_wh: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Power {
    pub ppd: bool,
    pub profiles: Vec<String>,
    pub active_profile: Option<String>,
    pub driver: String,
    pub pstate_status: Option<String>,
    pub governor: String,
    pub governors: Vec<String>,
    pub epp: Option<String>,
    pub epps: Vec<String>,
    pub boost: Option<bool>,
    pub hw_min_khz: u64,
    pub hw_max_khz: u64,
    pub max_khz: u64,
    pub min_khz: u64,
    pub cur_khz: Vec<u64>,
    pub battery: Option<Battery>,
}

pub async fn read_state() -> Power {
    let pol = PathBuf::from(CPUFREQ).join("policy0");
    let words = |f: &str| -> Vec<String> {
        read(pol.join(f))
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default()
    };
    let mut cur = Vec::new();
    if let Ok(dir) = std::fs::read_dir(CPUFREQ) {
        let mut pols: Vec<_> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("policy"))
            })
            .collect();
        pols.sort_by_key(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.trim_start_matches("policy").parse::<u32>().ok())
                .unwrap_or(0)
        });
        for p in pols {
            cur.push(read_u64(p.join("scaling_cur_freq")).unwrap_or(0));
        }
    }
    let mut s = Power {
        driver: read(pol.join("scaling_driver")).unwrap_or_else(|| "none".into()),
        pstate_status: read("/sys/devices/system/cpu/amd_pstate/status")
            .or_else(|| read("/sys/devices/system/cpu/intel_pstate/status")),
        governor: read(pol.join("scaling_governor")).unwrap_or_default(),
        governors: words("scaling_available_governors"),
        epp: read(pol.join("energy_performance_preference")),
        epps: words("energy_performance_available_preferences"),
        boost: read(PathBuf::from(CPUFREQ).join("boost")).map(|b| b == "1"),
        hw_min_khz: read_u64(pol.join("cpuinfo_min_freq")).unwrap_or(0),
        hw_max_khz: read_u64(pol.join("cpuinfo_max_freq")).unwrap_or(0),
        max_khz: read_u64(pol.join("scaling_max_freq")).unwrap_or(0),
        min_khz: read_u64(pol.join("scaling_min_freq")).unwrap_or(0),
        cur_khz: cur,
        ..Default::default()
    };
    // EPP lists sometimes include `default`; it is not a setting to offer.
    s.epps.retain(|e| e != "default" && e != "custom");

    if let Ok(p) = proxy(
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    )
    .await
        && let Ok(active) = p.get_property::<String>("ActiveProfile").await
    {
        s.ppd = true;
        s.active_profile = Some(active);
        let list: Vec<HashMap<String, OwnedValue>> =
            p.get_property("Profiles").await.unwrap_or_default();
        s.profiles = list
            .iter()
            .filter_map(|m| {
                m.get("Profile")
                    .and_then(|v| String::try_from(v.clone()).ok())
            })
            .collect();
    }

    if let Ok(p) = proxy(
        "org.freedesktop.UPower",
        "/org/freedesktop/UPower/devices/DisplayDevice",
        "org.freedesktop.UPower.Device",
    )
    .await
        && p.get_property::<bool>("IsPresent").await.unwrap_or(false)
    {
        s.battery = Some(Battery {
            percent: p.get_property("Percentage").await.unwrap_or(0.0),
            state: p.get_property("State").await.unwrap_or(0),
            time_to_empty: p.get_property("TimeToEmpty").await.unwrap_or(0),
            time_to_full: p.get_property("TimeToFull").await.unwrap_or(0),
            rate_w: p.get_property("EnergyRate").await.unwrap_or(0.0),
            energy_wh: p.get_property("Energy").await.unwrap_or(0.0),
            energy_full_wh: p.get_property("EnergyFull").await.unwrap_or(0.0),
        });
    }
    s
}

pub async fn set_profile(profile: String) -> Result<(), String> {
    let p = proxy(
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    )
    .await?;
    p.set_property("ActiveProfile", profile)
        .await
        .map_err(short_err)
}

/// Runs `pkexec sketch-power <key> <value>`.
pub async fn helper(key: &'static str, value: String) -> Result<(), String> {
    pkexec("sketch-power", &[key, &value]).await
}

/// Runs `pkexec <name> <args>`; the helper sits next to this binary.
pub async fn pkexec(name: &str, args: &[&str]) -> Result<(), String> {
    pkexec_input(name, args, None)
        .await
        .map(|_| ())
        .map_err(|(_, e)| e)
}

/// Runs `pkexec <name> <args>` with `input` on standard input, so that
/// secrets never appear on a command line. Returns the helper's last line of
/// output, or its exit code and last line of errors.
pub async fn pkexec_input(
    name: &str,
    args: &[&str],
    input: Option<&str>,
) -> Result<String, (Option<i32>, String)> {
    use tokio::io::AsyncWriteExt;
    let fail = |e: String| (None, e);
    let exe = std::env::current_exe().map_err(|e| fail(short_err(e)))?;
    let dir = exe
        .parent()
        .ok_or_else(|| fail("no binary directory".into()))?;
    let helper = dir.join(name);
    if !helper.exists() {
        return Err(fail(format!("{name} helper is not installed")));
    }
    // User services may not have the setuid wrappers on PATH.
    let pkexec = if std::path::Path::new("/run/wrappers/bin/pkexec").exists() {
        "/run/wrappers/bin/pkexec"
    } else {
        "pkexec"
    };
    let mut child = tokio::process::Command::new(pkexec)
        .arg(&helper)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| fail(short_err(e)))?;
    if let Some(mut pipe) = child.stdin.take() {
        if let Some(data) = input {
            pipe.write_all(data.as_bytes())
                .await
                .map_err(|e| fail(format!("{name} input: {}", short_err(e))))?;
        }
        drop(pipe);
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| fail(short_err(e)))?;
    let last = |b: &[u8]| {
        String::from_utf8_lossy(b)
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let code = out.status.code();
    match code {
        Some(0) => Ok(last(&out.stdout)),
        // pkexec: the dialog was dismissed, or polkit said no.
        Some(126 | 127) => Err((code, "not authorized".into())),
        _ => {
            let e = last(&out.stderr);
            Err((
                code,
                if e.is_empty() {
                    format!("{name} exited with {}", out.status)
                } else {
                    short_err(e)
                },
            ))
        }
    }
}
