//! The ZFSKEY stick: checks the pool passphrase without changing anything,
//! seals it to this machine's TPM 2.0, and writes `zfs-key-<host>.cred` to
//! the stick's vfat partition labelled ZFSKEY (see the distribution's
//! usb-unlock module for how it is read at boot).

use std::path::Path;

use crate::disk::{self, Part};
use crate::sys::Sys;

pub const LABEL: &str = "ZFSKEY";
/// "Microsoft basic data", the GPT type for a FAT partition.
const BASIC_DATA: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";

/// The helper exits with this code when the stick has no ZFSKEY partition
/// and no erase was confirmed, so the panel can ask for the confirmation.
pub const NEEDS_ERASE: u8 = 3;

pub enum Error {
    NeedsErase(String),
    Other(String),
}

impl From<String> for Error {
    fn from(e: String) -> Self {
        Error::Other(e)
    }
}

pub struct Request<'a> {
    pub disk: &'a str,
    pub pool: &'a str,
    pub host: &'a str,
    /// Erase the stick when it has no ZFSKEY partition; the size the user
    /// confirmed.
    pub erase: Option<u64>,
}

pub fn check_pool(pool: &str) -> Result<(), String> {
    let ok = !pool.is_empty()
        && pool.len() <= 64
        && pool.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
        && pool
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'/'));
    if ok && !pool.contains("..") {
        Ok(())
    } else {
        Err(format!("{pool:?} is not a dataset name"))
    }
}

pub fn check_host(host: &str) -> Result<(), String> {
    let ok = (1..=63).contains(&host.len())
        && host
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !host.starts_with('-')
        && !host.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!("{host:?} is not a host name the stick can carry"))
    }
}

pub fn check_passphrase(p: &[u8]) -> Result<(), String> {
    if p.is_empty() || p.len() > 512 || p.iter().any(|&c| c == 0 || c == b'\n' || c == b'\r') {
        return Err("the passphrase must be one line of at most 512 bytes".into());
    }
    Ok(())
}

fn tpm2(sys: &dyn Sys) -> bool {
    sys.read(Path::new("/sys/class/tpm/tpm0/tpm_version_major"))
        .is_some_and(|v| v.trim() == "2")
}

fn key_partition(parts: &[Part]) -> Option<&Part> {
    parts
        .iter()
        .find(|p| p.label == LABEL && p.fstype == "vfat")
}

pub fn write(sys: &mut dyn Sys, req: &Request<'_>, passphrase: &[u8]) -> Result<String, Error> {
    check_pool(req.pool)?;
    check_host(req.host)?;
    check_passphrase(passphrase)?;
    if !tpm2(sys) {
        return Err(Error::Other("this machine has no TPM 2.0".into()));
    }
    let stick = disk::inspect(sys, req.disk)?;

    // Checks the passphrase against the pool; -n changes nothing.
    sys.run(
        "zfs",
        &["load-key", "-n", "-L", "prompt", req.pool],
        Some(passphrase),
    )
    .map_err(|_| format!("the passphrase does not unlock {}", req.pool))?;

    let part = match (key_partition(&stick.parts), req.erase) {
        (Some(p), _) => p.path.clone(),
        (None, None) => {
            return Err(Error::NeedsErase(format!(
                "{} has no vfat partition labelled {LABEL}",
                stick.path
            )));
        }
        (None, Some(size)) => disk::erase(sys, &stick, size, BASIC_DATA, "mkfs.vfat", "-n", LABEL)?,
    };

    let tmp = sys.temp_dir()?;
    let res = seal_and_copy(sys, &tmp, &part, req.host, passphrase);
    sys.remove_dir(&tmp);
    res.map_err(Error::Other)
}

fn seal_and_copy(
    sys: &mut dyn Sys,
    tmp: &Path,
    part: &str,
    host: &str,
    passphrase: &[u8],
) -> Result<String, String> {
    let sealed = sys.run(
        "systemd-creds",
        &["encrypt", "--with-key=tpm2", "--name=zfs-key", "-", "-"],
        Some(passphrase),
    )?;
    // Proves the TPM opens what it sealed before anything is written.
    let cred = tmp.join("zfs-key.cred");
    sys.write_private(&cred, &sealed)?;
    let cred_s = cred.to_string_lossy().into_owned();
    let back = sys.run(
        "systemd-creds",
        &["decrypt", "--name=zfs-key", &cred_s, "-"],
        None,
    )?;
    if back != passphrase {
        return Err("the TPM did not give back the sealed passphrase".into());
    }

    let mnt = tmp.join("mnt");
    let mnt_s = mnt.to_string_lossy().into_owned();
    sys.run("mkdir", &[&mnt_s], None)?;
    sys.run(
        "mount",
        &["-t", "vfat", "-o", "nosuid,nodev,noexec", part, &mnt_s],
        None,
    )?;
    let name = format!("zfs-key-{host}.cred");
    let written = sys.write_private(&mnt.join(&name), &sealed);
    let unmounted = sys.run("umount", &[&mnt_s], None);
    written?;
    unmounted?;
    Ok(format!("wrote {name} to the {LABEL} partition {part}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::fake::Fake;

    const STICK: &str = r#"{"blockdevices":[{"name":"sdb","path":"/dev/sdb","size":8000000000,
        "type":"disk","tran":"usb","rm":true,"hotplug":true,"label":null,"fstype":null,
        "mountpoints":[null],"model":"Stick",
        "children":[{"name":"sdb1","path":"/dev/sdb1","size":7999000000,"type":"part",
        "label":"DATA","fstype":"exfat","mountpoints":[null]}]}]}"#;

    fn fake(lsblk: &str) -> Fake {
        let mut f = Fake::default();
        f.files
            .insert("/sys/class/tpm/tpm0/tpm_version_major".into(), "2\n".into());
        f.answer("lsblk", Ok(lsblk));
        f.answer("systemd-creds encrypt", Ok("SEALED"));
        f.answer("systemd-creds decrypt", Ok("secret"));
        f
    }

    fn req(erase: Option<u64>) -> Request<'static> {
        Request {
            disk: "/dev/sdb",
            pool: "rpool",
            host: "box",
            erase,
        }
    }

    fn destructive(f: &Fake) -> bool {
        ["wipefs", "sfdisk", "mkfs", "mount", "write /run/t/mnt"]
            .iter()
            .any(|p| f.ran(p))
    }

    #[test]
    fn wrong_passphrase_changes_nothing() {
        let mut f = fake(STICK);
        f.answer("zfs load-key", Err("Incorrect key provided"));
        let r = write(&mut f, &req(Some(8_000_000_000)), b"secret");
        assert!(matches!(r, Err(Error::Other(e)) if e.contains("does not unlock")));
        assert!(f.ran("zfs load-key -n -L prompt rpool <secret"));
        assert!(!destructive(&f));
    }

    #[test]
    fn no_key_partition_asks_before_erasing() {
        let mut f = fake(STICK);
        assert!(matches!(
            write(&mut f, &req(None), b"secret"),
            Err(Error::NeedsErase(_))
        ));
        assert!(!destructive(&f));
    }

    #[test]
    fn a_different_stick_is_not_erased() {
        let mut f = fake(STICK);
        assert!(write(&mut f, &req(Some(16_000_000_000)), b"secret").is_err());
        assert!(!destructive(&f));
    }

    #[test]
    fn erases_formats_seals_and_writes() {
        let mut f = fake(STICK);
        let r = write(&mut f, &req(Some(8_000_000_000)), b"secret");
        assert!(r.is_ok());
        let order: Vec<usize> = [
            "zfs load-key",
            "wipefs --all /dev/sdb",
            "sfdisk",
            "mkfs.vfat -n ZFSKEY /dev/sdb1",
            "systemd-creds encrypt --with-key=tpm2 --name=zfs-key - - <secret",
            "systemd-creds decrypt",
            "mount -t vfat",
            "write /run/t/mnt/zfs-key-box.cred",
            "umount",
            "rmdir /run/t",
        ]
        .iter()
        .filter_map(|p| f.log.iter().position(|l| l.starts_with(p)))
        .collect();
        assert_eq!(order.len(), 10, "{:#?}", f.log);
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{:#?}", f.log);
        assert_eq!(
            f.written.get(Path::new("/run/t/mnt/zfs-key-box.cred")),
            Some(&b"SEALED".to_vec())
        );
    }

    #[test]
    fn uses_an_existing_partition_without_erasing() {
        let mut f = fake(&STICK.replace(
            "\"DATA\",\"fstype\":\"exfat\"",
            "\"ZFSKEY\",\"fstype\":\"vfat\"",
        ));
        assert!(write(&mut f, &req(None), b"secret").is_ok());
        assert!(!f.ran("wipefs") && !f.ran("sfdisk"));
        assert!(f.ran("mount -t vfat -o nosuid,nodev,noexec /dev/sdb1 /run/t/mnt"));
    }

    #[test]
    fn refuses_without_tpm_or_on_a_pool_disk() {
        let mut f = fake(STICK);
        f.files.clear();
        assert!(write(&mut f, &req(None), b"secret").is_err());
        let mut f = fake(&STICK.replace("\"exfat\"", "\"zfs_member\""));
        assert!(write(&mut f, &req(Some(8_000_000_000)), b"secret").is_err());
        assert!(!f.ran("zfs") && !destructive(&f));
    }

    #[test]
    fn a_failed_seal_check_writes_nothing() {
        let mut f = fake(&STICK.replace(
            "\"DATA\",\"fstype\":\"exfat\"",
            "\"ZFSKEY\",\"fstype\":\"vfat\"",
        ));
        f.answer("systemd-creds decrypt", Ok("other"));
        assert!(write(&mut f, &req(None), b"secret").is_err());
        assert!(!f.ran("mount") && f.ran("rmdir /run/t"));
    }

    #[test]
    fn validates_arguments() {
        assert!(check_pool("rpool").is_ok() && check_pool("rpool/safe").is_ok());
        for bad in ["", "-o", "rpool;x", "../x", "rpool x"] {
            assert!(check_pool(bad).is_err(), "{bad}");
        }
        assert!(check_host("my-box").is_ok());
        for bad in ["", "-a", "A", "a.b", "a/b"] {
            assert!(check_host(bad).is_err(), "{bad}");
        }
        assert!(check_passphrase(b"one line").is_ok());
        assert!(check_passphrase(b"").is_err() && check_passphrase(b"a\nb").is_err());
    }
}
