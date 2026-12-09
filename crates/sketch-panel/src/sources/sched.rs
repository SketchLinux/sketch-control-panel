//! sched_ext through `scx_loader` (`org.scx.Loader` on the system bus).

use super::{proxy, read, short_err};

const DEST: &str = "org.scx.Loader";
const PATH: &str = "/org/scx/Loader";
const IFACE: &str = "org.scx.Loader";

/// scx_loader mode numbers, in order.
pub const MODES: [&str; 5] = ["AUTO", "GAMING", "POWERSAVE", "LOW LATENCY", "SERVER"];

#[derive(Debug, Clone, Default)]
pub struct Sched {
    pub reachable: bool,
    pub current: Option<String>,
    pub mode: u32,
    pub args: Vec<String>,
    pub default: String,
    pub default_mode: u32,
    pub supported: Vec<String>,
    /// `/sys/kernel/sched_ext/state` (enabled, disabled, …).
    pub kernel_state: String,
    /// `/sys/kernel/sched_ext/root/ops`, the BPF scheduler the kernel runs.
    pub kernel_ops: Option<String>,
    /// Flags each mode passes to the running scheduler.
    pub mode_args: Vec<(u32, Vec<String>)>,
}

pub async fn read_state() -> Sched {
    let mut s = Sched {
        kernel_state: read("/sys/kernel/sched_ext/state").unwrap_or_else(|| "unavailable".into()),
        kernel_ops: read("/sys/kernel/sched_ext/root/ops"),
        ..Default::default()
    };
    let Ok(p) = proxy(DEST, PATH, IFACE).await else {
        return s;
    };
    if let Ok(cur) = p.get_property::<String>("CurrentScheduler").await {
        s.reachable = true;
        s.current = (cur != "unknown" && !cur.is_empty()).then_some(cur);
    }
    s.mode = p.get_property("SchedulerMode").await.unwrap_or(0);
    s.args = p
        .get_property("CurrentSchedulerArgs")
        .await
        .unwrap_or_default();
    s.default = p.get_property("DefaultScheduler").await.unwrap_or_default();
    s.default_mode = p.get_property("DefaultMode").await.unwrap_or(0);
    s.supported = p
        .get_property("SupportedSchedulers")
        .await
        .unwrap_or_default();
    if let Some(cur) = &s.current {
        s.mode_args = p
            .call::<_, _, Vec<(u32, Vec<String>)>>("SchedulerModeArgs", &(cur.as_str(),))
            .await
            .unwrap_or_default();
        s.mode_args.sort_by_key(|(m, _)| *m);
    }
    s
}

pub async fn switch(name: String, mode: u32) -> Result<(), String> {
    let p = proxy(DEST, PATH, IFACE).await?;
    let running = p
        .get_property::<String>("CurrentScheduler")
        .await
        .map_err(short_err)?;
    let method = if running == "unknown" {
        "StartScheduler"
    } else {
        "SwitchScheduler"
    };
    p.call::<_, _, ()>(method, &(name, mode))
        .await
        .map_err(short_err)
}

pub async fn restore_default() -> Result<(), String> {
    proxy(DEST, PATH, IFACE)
        .await?
        .call::<_, _, ()>("RestoreDefault", &())
        .await
        .map_err(short_err)
}

pub async fn stop() -> Result<(), String> {
    proxy(DEST, PATH, IFACE)
        .await?
        .call::<_, _, ()>("StopScheduler", &())
        .await
        .map_err(short_err)
}

/// One-line descriptions of the schedulers scx ships, for the sheet's legend.
pub fn describe(name: &str) -> &'static str {
    match name.trim_start_matches("scx_") {
        "lavd" => "Latency-criticality aware; tuned for games and interactive load",
        "bpfland" => "Prioritises interactive tasks; good desktop default",
        "rusty" => "Multi-domain load balancer in userspace Rust",
        "rustland" => "Userspace scheduling in Rust; experimental",
        "flash" => "Fair, low-latency, EDF-based",
        "p2dq" => "Pick-two load balancing across DSQs",
        "tickless" => "Reduces timer ticks for server and HPC load",
        _ => "sched_ext BPF scheduler",
    }
}
