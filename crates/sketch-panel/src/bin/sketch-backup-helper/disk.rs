//! Removable disks: what the helper accepts, and erasing one into a single
//! labelled partition.

use crate::sys::Sys;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Part {
    pub path: String,
    pub label: String,
    pub fstype: String,
    pub mounted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Disk {
    pub path: String,
    pub size: u64,
    pub removable: bool,
    pub mounted: bool,
    pub zfs: bool,
    pub parts: Vec<Part>,
}

/// `sdb` or `mmcblk0`: the whole-disk names a USB stick or card reader gets.
pub fn check_disk_name(dev: &str) -> Result<&str, String> {
    let name = dev
        .strip_prefix("/dev/")
        .ok_or_else(|| format!("{dev} is not a /dev path"))?;
    let ok = if let Some(rest) = name.strip_prefix("sd") {
        (1..=2).contains(&rest.len()) && rest.bytes().all(|c| c.is_ascii_lowercase())
    } else if let Some(rest) = name.strip_prefix("mmcblk") {
        (1..=2).contains(&rest.len()) && rest.bytes().all(|c| c.is_ascii_digit())
    } else {
        false
    };
    if ok {
        Ok(name)
    } else {
        Err(format!("{dev} is not a whole removable disk"))
    }
}

fn flag(v: &serde_json::Value) -> bool {
    v.as_bool()
        .unwrap_or_else(|| v.as_str() == Some("1") || v.as_u64() == Some(1))
}

fn mounted(v: &serde_json::Value) -> bool {
    match &v["mountpoints"] {
        serde_json::Value::Array(a) => a.iter().any(|m| m.as_str().is_some_and(|s| !s.is_empty())),
        _ => v["mountpoint"].as_str().is_some_and(|s| !s.is_empty()),
    }
}

/// Reads one disk and its partitions with lsblk.
pub fn inspect(sys: &mut dyn Sys, dev: &str) -> Result<Disk, String> {
    check_disk_name(dev)?;
    let out = sys.run(
        "lsblk",
        &[
            "--json",
            "--bytes",
            "--output",
            "NAME,PATH,SIZE,TYPE,TRAN,RM,HOTPLUG,LABEL,FSTYPE,MOUNTPOINTS",
            dev,
        ],
        None,
    )?;
    let v: serde_json::Value =
        serde_json::from_slice(&out).map_err(|e| format!("lsblk output: {e}"))?;
    let d = &v["blockdevices"][0];
    if d["type"].as_str() != Some("disk") || d["path"].as_str() != Some(dev) {
        return Err(format!("{dev} is not a disk"));
    }
    let s = |x: &serde_json::Value, k: &str| x[k].as_str().unwrap_or_default().trim().to_owned();
    let mut disk = Disk {
        path: dev.to_owned(),
        size: d["size"]
            .as_u64()
            .or_else(|| d["size"].as_str().and_then(|x| x.parse().ok()))
            .unwrap_or(0),
        removable: flag(&d["rm"]) || flag(&d["hotplug"]) || d["tran"].as_str() == Some("usb"),
        mounted: mounted(d),
        zfs: d["fstype"].as_str() == Some("zfs_member"),
        parts: Vec::new(),
    };
    if let Some(children) = d["children"].as_array() {
        for c in children {
            disk.zfs |= c["fstype"].as_str() == Some("zfs_member");
            disk.parts.push(Part {
                path: s(c, "path"),
                label: s(c, "label"),
                fstype: s(c, "fstype"),
                mounted: mounted(c),
            });
        }
    }
    if !disk.removable {
        return Err(format!("{dev} is not a removable disk"));
    }
    if disk.zfs {
        return Err(format!(
            "{dev} holds a ZFS pool; it is not erased or written"
        ));
    }
    Ok(disk)
}

/// The first partition's device path.
pub fn first_partition(dev: &str) -> String {
    if dev.starts_with("/dev/mmcblk") {
        format!("{dev}p1")
    } else {
        format!("{dev}1")
    }
}

/// Erases `disk` into one GPT partition and formats it. The caller passes
/// the size the user saw when confirming, so a stick swapped since then is
/// refused.
pub fn erase(
    sys: &mut dyn Sys,
    disk: &Disk,
    expect_size: u64,
    type_guid: &str,
    mkfs: &str,
    label_flag: &str,
    label: &str,
) -> Result<String, String> {
    if disk.size != expect_size {
        return Err(format!(
            "{} is not the disk that was confirmed (size {} instead of {expect_size})",
            disk.path, disk.size
        ));
    }
    if disk.mounted || disk.parts.iter().any(|p| p.mounted) {
        return Err(format!("{} is in use; unmount it first", disk.path));
    }
    sys.run("wipefs", &["--all", &disk.path], None)?;
    let script = format!("label: gpt\ntype={type_guid}, name={label}\n");
    sys.run(
        "sfdisk",
        &["--wipe", "always", "--quiet", &disk.path],
        Some(script.as_bytes()),
    )?;
    sys.run("udevadm", &["settle"], None)?;
    let part = first_partition(&disk.path);
    sys.run(mkfs, &[label_flag, label, &part], None)?;
    sys.run("udevadm", &["settle"], None)?;
    Ok(part)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_names() {
        assert!(check_disk_name("/dev/sdb").is_ok());
        assert!(check_disk_name("/dev/mmcblk0").is_ok());
        for bad in [
            "/dev/sdb1",
            "/dev/nvme0n1",
            "/dev/mmcblk0p1",
            "sdb",
            "/dev/sd",
            "/dev/../sda",
            "/dev/sdb --x",
        ] {
            assert!(check_disk_name(bad).is_err(), "{bad}");
        }
        assert_eq!(first_partition("/dev/mmcblk0"), "/dev/mmcblk0p1");
    }
}
