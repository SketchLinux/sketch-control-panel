//! `sketch-backup-helper`: the privileged steps of the Backup sheet, run by
//! `pkexec`. Every argument is checked before anything runs; secrets come on
//! standard input, never on the command line.
//!
//! Usage:
//!   sketch-backup-helper switch <nixos-system-store-path>
//!   sketch-backup-helper secret key|env <target>          (secret on stdin)
//!   sketch-backup-helper rclone <remote>                  (section on stdin)
//!   sketch-backup-helper usb-key <disk> <pool> [--erase <bytes>]  (passphrase on stdin)
//!   sketch-backup-helper backup-disk <disk> <bytes> <target>

mod disk;
mod secrets;
mod switch;
mod sys;
mod usbkey;

use std::io::Read;
use std::process::ExitCode;

use sys::{Real, Sys};

const USAGE: &str = "usage: sketch-backup-helper switch <path> | secret key|env <target> | \
rclone <remote> | usb-key <disk> <pool> [--erase <bytes>] | backup-disk <disk> <bytes> <target>";

/// GPT type "Linux filesystem data".
const LINUX_DATA: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

fn stdin_text() -> Result<String, String> {
    let mut buf = Vec::new();
    std::io::stdin()
        .take(64 * 1024 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("reading input: {e}"))?;
    if buf.len() > 64 * 1024 {
        return Err("input is too long".into());
    }
    String::from_utf8(buf).map_err(|_| "input is not UTF-8".into())
}

fn size(arg: &str) -> Result<u64, String> {
    arg.parse()
        .map_err(|_| format!("{arg:?} is not a size in bytes"))
}

/// The ext4 label of a backup disk: `SKB-<target>`, at most 16 bytes.
pub fn backup_label(target: &str) -> Result<String, String> {
    secrets::check_name(target)?;
    let label = format!("SKB-{target}");
    if label.len() > 16 {
        return Err(format!(
            "{target:?} is too long for a disk label (12 characters)"
        ));
    }
    Ok(label)
}

fn backup_disk(sys: &mut dyn Sys, dev: &str, bytes: u64, target: &str) -> Result<String, String> {
    let label = backup_label(target)?;
    let d = disk::inspect(sys, dev)?;
    let part = disk::erase(sys, &d, bytes, LINUX_DATA, "mkfs.ext4", "-L", &label)?;
    Ok(format!("erased {dev} and made {part} labelled {label}"))
}

fn run(args: &[String]) -> Result<String, (u8, String)> {
    let usage = || (2, USAGE.to_owned());
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut sys = Real;
    let fail = |e: String| (1, e);
    match a.as_slice() {
        ["switch", path] => switch::switch(&mut sys, path).map_err(fail),
        ["secret", kind @ ("key" | "env"), target] => {
            secrets::check_name(target).map_err(fail)?;
            let data = stdin_text().map_err(fail)?;
            secrets::write_secret(&mut sys, kind, target, &data).map_err(fail)
        }
        ["rclone", remote] => {
            secrets::check_name(remote).map_err(fail)?;
            let body = stdin_text().map_err(fail)?;
            secrets::write_rclone(&mut sys, remote, &body).map_err(fail)
        }
        ["usb-key", dev, pool, rest @ ..] => {
            disk::check_disk_name(dev).map_err(fail)?;
            usbkey::check_pool(pool).map_err(fail)?;
            let erase = match rest {
                [] => None,
                ["--erase", bytes] => Some(size(bytes).map_err(fail)?),
                _ => return Err(usage()),
            };
            let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|h| h.trim().to_owned())
                .map_err(|e| fail(format!("hostname: {e}")))?;
            let pass = stdin_text().map_err(fail)?;
            let pass = pass.strip_suffix('\n').unwrap_or(&pass);
            let req = usbkey::Request {
                disk: dev,
                pool,
                host: &host,
                erase,
            };
            usbkey::write(&mut sys, &req, pass.as_bytes()).map_err(|e| match e {
                usbkey::Error::NeedsErase(m) => (usbkey::NEEDS_ERASE, m),
                usbkey::Error::Other(m) => (1, m),
            })
        }
        ["backup-disk", dev, bytes, target] => {
            let bytes = size(bytes).map_err(fail)?;
            backup_disk(&mut sys, dev, bytes, target).map_err(fail)
        }
        _ => Err(usage()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err((code, e)) => {
            eprintln!("{e}");
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn refuses_bad_arguments_before_doing_anything() {
        for bad in [
            "",
            "switch",
            "switch /tmp/x",
            "secret pass nas",
            "secret key ../x",
            "rclone A",
            "usb-key /dev/sda1 rpool",
            "usb-key /dev/sdb rpool --erase",
            "usb-key /dev/sdb rpool --erase 12x",
            "usb-key /dev/sdb -o",
            "backup-disk /dev/sdb 100 averyveryverylongname",
            "backup-disk /dev/nvme0n1 100 usb",
        ] {
            let r = run(&args(bad));
            assert!(r.is_err(), "{bad}");
        }
        assert_eq!(run(&args("frobnicate")).err().map(|e| e.0), Some(2));
    }

    #[test]
    fn labels() {
        assert_eq!(backup_label("usb").ok().as_deref(), Some("SKB-usb"));
        assert!(backup_label("thirteenchars").is_err());
    }
}
