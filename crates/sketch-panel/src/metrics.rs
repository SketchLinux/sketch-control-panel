//! Live system readings for the Pulse sheet, sampled about once a second.

use std::collections::VecDeque;
use std::fs;

use sysinfo::{Components, CpuRefreshKind, MemoryRefreshKind, Networks, RefreshKind, System};

/// Network history length in samples (one per second).
pub const NET_HISTORY: usize = 60;

#[derive(Debug, Clone, Default)]
pub struct Pulse {
    pub host: String,
    pub uptime_secs: u64,
    pub cpu_total: f32,
    pub cores: Vec<f32>,
    pub freq_mhz: u64,
    pub cpu_brand: String,
    pub load_avg: (f64, f64, f64),
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub arc_bytes: Option<u64>,
    pub net_iface: String,
    pub net_rx: VecDeque<f64>,
    pub net_tx_now: f64,
    pub temps: Vec<(String, f32)>,
    pub psi_cpu: Option<f32>,
    pub psi_mem: Option<f32>,
    pub psi_io: Option<f32>,
}

pub struct Sampler {
    sys: Option<System>,
    nets: Option<Networks>,
    comps: Option<Components>,
    history: VecDeque<f64>,
    iface: Option<String>,
}

impl Sampler {
    pub fn new() -> Self {
        let sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::everything())
                .with_memory(MemoryRefreshKind::everything()),
        )
        .ok();
        Self {
            sys,
            nets: Networks::new_with_refreshed_list().ok(),
            comps: Components::new_with_refreshed_list().ok(),
            history: VecDeque::from(vec![0.0; NET_HISTORY]),
            iface: None,
        }
    }

    /// Takes one reading. Call about once a second; rates assume that interval.
    pub fn sample(&mut self, interval_secs: f64) -> Pulse {
        if let Some(sys) = &mut self.sys {
            sys.refresh_cpu_all();
            sys.refresh_memory();
        }
        if let Some(n) = &mut self.nets {
            n.refresh(true);
        }
        if let Some(c) = &mut self.comps {
            c.refresh(true);
        }

        let cpus = self.sys.as_ref().map(|s| s.cpus()).unwrap_or(&[]);
        let cores: Vec<f32> = cpus.iter().map(|c| c.usage() / 100.0).collect();
        let freq_mhz = cpus.iter().map(|c| c.frequency()).max().unwrap_or(0);
        let cpu_brand = cpus
            .first()
            .map(|c| c.brand().trim().to_owned())
            .unwrap_or_default();

        // Follow the busiest non-loopback interface, sticking to it once chosen.
        let mut rx_tx = (0.0, 0.0);
        if let Some(nets) = &self.nets {
            if self.iface.is_none() {
                self.iface = nets
                    .iter()
                    .filter(|(name, _)| name.as_os_str() != "lo")
                    .max_by_key(|(_, d)| d.total_received())
                    .map(|(name, _)| name.to_string_lossy().into_owned());
            }
            if let Some(want) = &self.iface
                && let Some((_, d)) = nets.iter().find(|(n, _)| n.to_string_lossy() == *want)
            {
                rx_tx = (d.received() as f64, d.transmitted() as f64);
            }
        }
        let (rx, tx) = rx_tx;
        let per_sec = |b: f64| b / interval_secs.max(0.1) / 1_000_000.0;
        self.history.push_back(per_sec(rx));
        while self.history.len() > NET_HISTORY {
            self.history.pop_front();
        }

        let mut temps: Vec<(String, f32)> = self
            .comps
            .iter()
            .flat_map(|c| c.iter())
            .filter_map(|c| c.temperature().map(|t| (c.label().to_owned(), t)))
            .filter(|(_, t)| t.is_finite() && *t > 0.0)
            .collect();
        temps.sort_by(|a, b| b.1.total_cmp(&a.1));
        temps.truncate(6);

        let load = System::load_average().ok();
        let sys = self.sys.as_ref();
        Pulse {
            // SKETCH_PANEL_HOSTNAME relabels the sheet, e.g. for screenshots.
            host: std::env::var("SKETCH_PANEL_HOSTNAME")
                .ok()
                .or_else(|| System::host_name().ok())
                .unwrap_or_else(|| "localhost".into()),
            uptime_secs: System::uptime().unwrap_or(0),
            cpu_total: sys.map(|s| s.global_cpu_usage() / 100.0).unwrap_or(0.0),
            cores,
            freq_mhz,
            cpu_brand,
            load_avg: load.map(|l| (l.one, l.five, l.fifteen)).unwrap_or_default(),
            mem_total: sys.map(System::total_memory).unwrap_or(0),
            mem_used: sys.map(System::used_memory).unwrap_or(0),
            swap_total: sys.map(System::total_swap).unwrap_or(0),
            swap_used: sys.map(System::used_swap).unwrap_or(0),
            arc_bytes: zfs_arc_size(),
            net_iface: self.iface.clone().unwrap_or_else(|| "—".into()),
            net_rx: self.history.clone(),
            net_tx_now: per_sec(tx),
            temps,
            psi_cpu: psi("cpu"),
            psi_mem: psi("memory"),
            psi_io: psi("io"),
        }
    }
}

fn zfs_arc_size() -> Option<u64> {
    let s = fs::read_to_string("/proc/spl/kstat/zfs/arcstats").ok()?;
    s.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        (it.next()? == "size").then(|| it.nth(1)?.parse().ok())?
    })
}

/// `some avg10` from `/proc/pressure/<kind>`, in percent.
fn psi(kind: &str) -> Option<f32> {
    let s = fs::read_to_string(format!("/proc/pressure/{kind}")).ok()?;
    let line = s.lines().find(|l| l.starts_with("some"))?;
    line.split_whitespace()
        .find_map(|f| f.strip_prefix("avg10="))
        .and_then(|v| v.parse().ok())
}

pub fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

pub fn uptime_text(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3_600;
    let m = (secs % 3_600) / 60;
    if d > 0 {
        format!("{d} D {h} H")
    } else {
        format!("{h} H {m} MIN")
    }
}
