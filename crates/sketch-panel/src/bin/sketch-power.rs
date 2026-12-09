//! `sketch-power`: the one privileged step of the control panel. Run by `pkexec`,
//! it writes a single cpufreq setting to every policy after checking the value
//! against what the kernel advertises. It accepts nothing else.
//!
//! Usage: `sketch-power governor <name>` | `epp <preference>` | `boost on|off` |
//! `max-freq <kHz>`

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const CPUFREQ: &str = "/sys/devices/system/cpu/cpufreq";

fn policies() -> Vec<PathBuf> {
    let Ok(dir) = fs::read_dir(CPUFREQ) else {
        return Vec::new();
    };
    dir.flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with("policy") && n[6..].chars().all(|c| c.is_ascii_digit())
            })
        })
        .collect()
}

fn read(p: &Path) -> String {
    fs::read_to_string(p)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn write_all(file: &str, value: &str, allowed: impl Fn(&Path) -> bool) -> Result<(), String> {
    let pols = policies();
    if pols.is_empty() {
        return Err("no cpufreq policies".into());
    }
    for p in &pols {
        if !allowed(p) {
            return Err(format!("{value} is not offered by {}", p.display()));
        }
    }
    for p in &pols {
        fs::write(p.join(file), value).map_err(|e| format!("{}: {e}", p.join(file).display()))?;
    }
    Ok(())
}

fn run(key: &str, value: &str) -> Result<(), String> {
    let listed =
        |f: &'static str| move |p: &Path| read(&p.join(f)).split_whitespace().any(|w| w == value);
    match key {
        "governor" => write_all(
            "scaling_governor",
            value,
            listed("scaling_available_governors"),
        ),
        "epp" => {
            if value == "default" || value == "custom" {
                return Err("choose a named preference".into());
            }
            write_all(
                "energy_performance_preference",
                value,
                listed("energy_performance_available_preferences"),
            )
        }
        "boost" => {
            let v = match value {
                "on" => "1",
                "off" => "0",
                _ => return Err("boost takes on or off".into()),
            };
            let path = Path::new(CPUFREQ).join("boost");
            fs::write(&path, v).map_err(|e| format!("{}: {e}", path.display()))
        }
        "max-freq" => {
            let khz: u64 = value.parse().map_err(|_| "max-freq takes kHz".to_owned())?;
            write_all("scaling_max_freq", &khz.to_string(), |p| {
                let lo = read(&p.join("cpuinfo_min_freq"))
                    .parse::<u64>()
                    .unwrap_or(u64::MAX);
                let hi = read(&p.join("cpuinfo_max_freq"))
                    .parse::<u64>()
                    .unwrap_or(0);
                (lo..=hi).contains(&khz)
            })
        }
        _ => Err(format!("unknown setting {key}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [key, value] = args.as_slice() else {
        eprintln!("usage: sketch-power governor|epp|boost|max-freq <value>");
        return ExitCode::from(2);
    };
    match run(key, value) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
