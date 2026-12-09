//! Switching to a system the panel has built as the user: the two root steps
//! of `nixos-rebuild switch`, for a store path that is a NixOS system.

use std::path::Path;

use crate::sys::Sys;

pub fn check_system(path: &str) -> Result<(), String> {
    let name = path
        .strip_prefix("/nix/store/")
        .ok_or_else(|| format!("{path} is not in /nix/store"))?;
    let (hash, rest) = name
        .split_once('-')
        .ok_or_else(|| format!("{path} is not a store path"))?;
    let hash_ok = hash.len() == 32 && hash.bytes().all(|c| c.is_ascii_alphanumeric());
    let rest_ok = rest.starts_with("nixos-system-")
        && rest
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'+'));
    if hash_ok && rest_ok {
        Ok(())
    } else {
        Err(format!("{path} is not a NixOS system"))
    }
}

pub fn switch(sys: &mut dyn Sys, path: &str) -> Result<String, String> {
    check_system(path)?;
    let activate = format!("{path}/bin/switch-to-configuration");
    if !sys.exists(Path::new(&activate)) {
        return Err(format!("{path} has no switch-to-configuration"));
    }
    sys.run(
        "nix-env",
        &["--profile", "/nix/var/nix/profiles/system", "--set", path],
        None,
    )?;
    // In its own unit, as nixos-rebuild does, so that restarting services
    // cannot stop the switch half way.
    sys.run(
        "systemd-run",
        &[
            "--collect",
            "--no-ask-password",
            "--pipe",
            "--quiet",
            "--service-type=exec",
            "--unit=nixos-rebuild-switch-to-configuration",
            "--wait",
            &activate,
            "switch",
        ],
        None,
    )?;
    Ok(format!("switched to {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::fake::Fake;

    const SYS: &str =
        "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-nixos-system-box-26.11.20261201.abc";

    #[test]
    fn validates_and_switches() {
        for bad in [
            "/nix/store/x-nixos-system-a",
            "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-hello",
            "/tmp/0123456789abcdfghijklmnpqrsvwxyz-nixos-system-a",
            "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-nixos-system-a/../../x",
        ] {
            assert!(check_system(bad).is_err(), "{bad}");
        }
        let mut f = Fake::default();
        assert!(switch(&mut f, SYS).is_err(), "not built");
        f.files.insert(
            format!("{SYS}/bin/switch-to-configuration").into(),
            String::new(),
        );
        assert!(switch(&mut f, SYS).is_ok());
        assert_eq!(f.log.len(), 2);
        assert!(f.log[1].ends_with("switch-to-configuration switch"));
    }
}
