//! Hardware: a parts list read from sysfs and procfs. PCI names come from
//! `pci.ids` (path baked in by the Nix build, or `SKETCH_PCI_IDS` at run time).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::{read, read_u64};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Cpu,
    Memory,
    Gpu,
    Accel,
    Storage,
    Network,
    Audio,
    Usb,
    Display,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Cpu => "PROCESSOR",
            Kind::Memory => "MEMORY",
            Kind::Gpu => "GRAPHICS",
            Kind::Accel => "ACCELERATOR",
            Kind::Storage => "STORAGE",
            Kind::Network => "NETWORK",
            Kind::Audio => "AUDIO",
            Kind::Usb => "USB DEVICE",
            Kind::Display => "DISPLAY",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Part {
    pub kind: Kind,
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct Hardware {
    pub vendor: String,
    pub product: String,
    pub board: String,
    pub firmware: String,
    pub kernel: String,
    pub parts: Vec<Part>,
}

fn pci_ids_path() -> Option<String> {
    std::env::var("SKETCH_PCI_IDS")
        .ok()
        .or_else(|| option_env!("SKETCH_PCI_IDS").map(str::to_owned))
        .or_else(|| {
            [
                "/run/current-system/sw/share/hwdata/pci.ids",
                "/usr/share/hwdata/pci.ids",
                "/usr/share/misc/pci.ids",
            ]
            .iter()
            .find(|p| Path::new(p).exists())
            .map(|p| (*p).to_owned())
        })
}

/// Looks up the wanted `(vendor, device)` pairs in `pci.ids`.
fn pci_names(want: &[(u16, u16)]) -> HashMap<(u16, u16), (String, String)> {
    let mut out = HashMap::new();
    let Some(text) = pci_ids_path().and_then(|p| fs::read_to_string(p).ok()) else {
        return out;
    };
    let mut vendor: Option<(u16, String)> = None;
    for line in text.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with("C ") {
            break; // class list follows the vendors
        }
        if !line.starts_with('\t') {
            let (id, name) = line.split_at(4.min(line.len()));
            vendor = u16::from_str_radix(id, 16)
                .ok()
                .map(|v| (v, name.trim().to_owned()));
        } else if !line.starts_with("\t\t")
            && let Some((v, vname)) = &vendor
        {
            let l = line.trim_start();
            if l.len() < 4 {
                continue;
            }
            let (id, name) = l.split_at(4);
            if let Ok(d) = u16::from_str_radix(id, 16)
                && want.contains(&(*v, d))
            {
                out.insert((*v, d), (vname.clone(), name.trim().to_owned()));
            }
        }
    }
    out
}

/// `Strix Halo [Radeon Graphics / Radeon 8050S / 8060S]` → `Radeon Graphics`.
fn device_name(d: &str) -> String {
    match (d.find('['), d.rfind(']')) {
        (Some(a), Some(b)) if b > a + 1 => d[a + 1..b]
            .split(" / ")
            .next()
            .unwrap_or(d)
            .trim()
            .to_owned(),
        _ => d.to_owned(),
    }
}

/// `32768K` → `32 MiB`.
fn cache_size(s: &str) -> String {
    match s.strip_suffix('K').and_then(|k| k.parse::<u64>().ok()) {
        Some(k) if k >= 1024 => format!("{} MiB", k / 1024),
        Some(k) => format!("{k} KiB"),
        None => s.to_owned(),
    }
}

fn hex(p: &Path) -> Option<u32> {
    u32::from_str_radix(read(p)?.trim_start_matches("0x"), 16).ok()
}

fn short_vendor(v: &str) -> String {
    let v = v.split(['[', ',']).next().unwrap_or(v).trim();
    for (long, short) in [
        ("Advanced Micro Devices", "AMD"),
        ("Intel", "Intel"),
        ("MEDIATEK", "MediaTek"),
        ("Sandisk", "SanDisk"),
        ("NVIDIA", "NVIDIA"),
        ("Realtek", "Realtek"),
        ("Samsung", "Samsung"),
    ] {
        if v.starts_with(long) {
            return short.to_owned();
        }
    }
    v.trim_end_matches(" Inc.")
        .trim_end_matches(" Corporation")
        .trim_end_matches(" Technology")
        .trim_end_matches(", Inc")
        .to_owned()
}

fn gib(b: u64) -> String {
    let g = b as f64 / 1024f64.powi(3);
    if g >= 1000.0 {
        format!("{:.1} TiB", g / 1024.0)
    } else {
        format!("{g:.0} GiB")
    }
}

pub fn read_state(outputs: &[sketch_core::OutputInfo]) -> Hardware {
    let dmi = |f: &str| read(format!("/sys/class/dmi/id/{f}")).unwrap_or_default();
    let mut hw = Hardware {
        vendor: dmi("sys_vendor"),
        product: dmi("product_name"),
        board: dmi("board_name"),
        firmware: format!("{} · {}", dmi("bios_version"), dmi("bios_date")),
        kernel: read("/proc/sys/kernel/osrelease").unwrap_or_default(),
        parts: Vec::new(),
    };

    // CPU: model, cores and threads from topology, L3 size.
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let model = cpuinfo
        .lines()
        .find_map(|l| {
            l.strip_prefix("model name")
                .map(|r| r.trim_start_matches([' ', '\t', ':']).to_owned())
        })
        .unwrap_or_else(|| "CPU".into());
    let mut threads = 0;
    let mut cores = std::collections::HashSet::new();
    if let Ok(dir) = fs::read_dir("/sys/devices/system/cpu") {
        for e in dir.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("cpu")
                && n[3..].chars().all(|c| c.is_ascii_digit())
                && !n[3..].is_empty()
            {
                threads += 1;
                if let Some(c) = read(e.path().join("topology/core_cpus_list")) {
                    cores.insert(c);
                }
            }
        }
    }
    let l3 = (0..6)
        .filter_map(|i| {
            let base = format!("/sys/devices/system/cpu/cpu0/cache/index{i}");
            (read(format!("{base}/level")).as_deref() == Some("3"))
                .then(|| read(format!("{base}/size")))?
        })
        .next();
    hw.parts.push(Part {
        kind: Kind::Cpu,
        name: model,
        detail: format!(
            "{} cores · {} threads{}",
            cores.len().max(1),
            threads,
            l3.map(|s| format!(" · L3 {}", cache_size(&s)))
                .unwrap_or_default()
        ),
    });

    let mem_kb = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            m.lines().find_map(|l| {
                l.strip_prefix("MemTotal:")
                    .map(|r| r.trim().trim_end_matches(" kB").trim().parse::<u64>().ok())
            })?
        })
        .unwrap_or(0);
    hw.parts.push(Part {
        kind: Kind::Memory,
        name: format!("{} usable", gib(mem_kb * 1024)),
        detail: "system RAM, as seen by the kernel".into(),
    });

    // PCI functions of interest.
    let mut pci = Vec::new();
    if let Ok(dir) = fs::read_dir("/sys/bus/pci/devices") {
        for e in dir.flatten() {
            let p = e.path();
            let (Some(class), Some(v), Some(d)) = (
                hex(&p.join("class")),
                hex(&p.join("vendor")),
                hex(&p.join("device")),
            ) else {
                continue;
            };
            let kind = match class >> 8 {
                0x0300..=0x03ff => Some(Kind::Gpu),
                0x0108 | 0x0106 => Some(Kind::Storage),
                0x0200..=0x02ff => Some(Kind::Network),
                0x0403 => Some(Kind::Audio),
                0x1200..=0x12ff => Some(Kind::Accel),
                _ => None,
            };
            if let Some(k) = kind {
                pci.push((
                    k,
                    v as u16,
                    d as u16,
                    e.file_name().to_string_lossy().into_owned(),
                ));
            }
        }
    }
    let names = pci_names(&pci.iter().map(|(_, v, d, _)| (*v, *d)).collect::<Vec<_>>());
    for (k, v, d, addr) in pci {
        let (name, detail) = match names.get(&(v, d)) {
            Some((vn, dn)) => (format!("{} {}", short_vendor(vn), device_name(dn)), addr),
            None => (format!("PCI {v:04x}:{d:04x}"), addr),
        };
        hw.parts.push(Part {
            kind: k,
            name,
            detail,
        });
    }

    // Block devices (whole disks only).
    if let Ok(dir) = fs::read_dir("/sys/block") {
        for e in dir.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if ["loop", "ram", "zram", "dm-", "md", "sr"]
                .iter()
                .any(|p| n.starts_with(p))
            {
                continue;
            }
            let p = e.path();
            let size = read_u64(p.join("size")).unwrap_or(0) * 512;
            if size == 0 {
                continue;
            }
            let model = read(p.join("device/model")).unwrap_or_else(|| n.clone());
            let rot = read(p.join("queue/rotational")).as_deref() == Some("1");
            let removable = read(p.join("removable")).as_deref() == Some("1")
                || p.join("device")
                    .canonicalize()
                    .is_ok_and(|c| c.to_string_lossy().contains("/usb"));
            let how = if n.starts_with("nvme") {
                "NVMe"
            } else if removable {
                "USB / removable"
            } else if rot {
                "spinning disk"
            } else {
                "SATA/SCSI"
            };
            hw.parts.push(Part {
                kind: Kind::Storage,
                name: format!("{model} · {}", gib(size)),
                detail: format!("{n} · {how}"),
            });
        }
    }

    for o in outputs {
        let name = format!("{} {}", o.make, o.model).trim().to_owned();
        hw.parts.push(Part {
            kind: Kind::Display,
            name: if name.is_empty() {
                o.name.clone()
            } else {
                name
            },
            detail: format!(
                "{} · {}×{} px · scale {:.2}{}",
                o.name,
                o.physical_width,
                o.physical_height,
                o.scale,
                if o.focused { " · focused" } else { "" }
            ),
        });
    }

    // USB peripherals (skip hubs and root controllers).
    if let Ok(dir) = fs::read_dir("/sys/bus/usb/devices") {
        let mut usb = Vec::new();
        for e in dir.flatten() {
            let p = e.path();
            let n = e.file_name().to_string_lossy().into_owned();
            if n.contains(':')
                || n.starts_with("usb")
                || read(p.join("bDeviceClass")).as_deref() == Some("09")
            {
                continue;
            }
            if let Some(prod) = read(p.join("product")) {
                let maker = read(p.join("manufacturer")).unwrap_or_default();
                usb.push(Part {
                    kind: Kind::Usb,
                    name: prod,
                    detail: maker,
                });
            }
        }
        usb.sort_by(|a, b| a.name.cmp(&b.name));
        hw.parts.extend(usb);
    }
    hw.parts.sort_by_key(|p| p.kind);
    hw
}
