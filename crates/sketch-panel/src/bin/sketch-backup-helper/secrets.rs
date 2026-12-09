//! Backup secrets in /persist/secrets, mode 600: a target's recovery key, its
//! credentials as an environment file, and rclone remotes in rclone.conf.

use std::path::Path;

use crate::sys::Sys;

pub const DIR: &str = "/persist/secrets";

/// Target and rclone remote names: what the panel lets the user type.
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = (1..=24).contains(&name.len())
        && name.bytes().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!("{name:?} is not a target name"))
    }
}

pub fn check_key(key: &str) -> Result<(), String> {
    let ok = (20..=256).contains(&key.len()) && key.bytes().all(|c| c.is_ascii_graphic());
    if ok {
        Ok(())
    } else {
        Err("the recovery key must be 20 to 256 printable characters".into())
    }
}

const ENV_KEYS: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_DEFAULT_REGION",
];

pub fn check_env(text: &str) -> Result<(), String> {
    let mut any = false;
    for line in text.lines() {
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| "environment lines are KEY=value".to_owned())?;
        if !ENV_KEYS.contains(&k) {
            return Err(format!("{k} is not a credential the helper writes"));
        }
        if v.is_empty() || v.len() > 512 || v.bytes().any(|c| c.is_ascii_control()) {
            return Err(format!("{k} has an empty, long or control-character value"));
        }
        any = true;
    }
    if any {
        Ok(())
    } else {
        Err("no credentials given".into())
    }
}

const RCLONE_TYPES: &[&str] = &["drive", "onedrive", "dropbox", "protondrive", "sftp"];

/// One remote's `key = value` lines, as rclone writes them.
pub fn check_section(text: &str) -> Result<(), String> {
    let mut ty = None;
    for line in text.lines() {
        let (k, v) = line
            .split_once(" = ")
            .ok_or_else(|| "rclone lines are `key = value`".to_owned())?;
        let key_ok = (1..=40).contains(&k.len())
            && k.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
        if !key_ok || v.len() > 16_384 || v.bytes().any(|c| c.is_ascii_control()) {
            return Err(format!("rclone line {k:?} is not accepted"));
        }
        if k == "type" {
            ty = Some(v);
        }
    }
    match ty {
        Some(t) if RCLONE_TYPES.contains(&t) => Ok(()),
        Some(t) => Err(format!("rclone type {t} is not accepted")),
        None => Err("the rclone remote has no type".into()),
    }
}

/// `conf` with the section `[name]` replaced by `body`, or `body` added.
pub fn merge_rclone(conf: &str, name: &str, body: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    for line in conf.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            skipping = &t[1..t.len() - 1] == name;
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!("[{name}]\n{}\n", body.trim_end()));
    out
}

fn ensure_dir(sys: &mut dyn Sys) -> Result<(), String> {
    if !sys.exists(Path::new(DIR)) {
        sys.run("mkdir", &["-p", "-m", "700", DIR], None)?;
    }
    Ok(())
}

/// `kind` is `key` or `env`.
pub fn write_secret(
    sys: &mut dyn Sys,
    kind: &str,
    target: &str,
    data: &str,
) -> Result<String, String> {
    check_name(target)?;
    let data = data.trim_end_matches('\n');
    let path = match kind {
        "key" => {
            check_key(data)?;
            let p = Path::new(DIR).join(format!("backup-{target}.key"));
            // Replacing a key would lock the user out of an existing backup;
            // the same key again (a retried step) is fine.
            if sys.exists(&p) {
                if sys.read(&p).is_some_and(|old| old.trim_end() == data) {
                    return Ok(format!("{} is already saved", p.display()));
                }
                return Err(format!(
                    "{} exists; the helper never replaces a recovery key",
                    p.display()
                ));
            }
            p
        }
        "env" => {
            check_env(data)?;
            Path::new(DIR).join(format!("backup-{target}.env"))
        }
        _ => return Err(format!("unknown secret kind {kind}")),
    };
    ensure_dir(sys)?;
    sys.write_private(&path, format!("{data}\n").as_bytes())?;
    Ok(format!("wrote {}", path.display()))
}

pub fn write_rclone(sys: &mut dyn Sys, remote: &str, body: &str) -> Result<String, String> {
    check_name(remote)?;
    check_section(body)?;
    ensure_dir(sys)?;
    let path = Path::new(DIR).join("rclone.conf");
    let old = sys.read(&path).unwrap_or_default();
    sys.write_private(&path, merge_rclone(&old, remote, body).as_bytes())?;
    Ok(format!("saved the {remote} remote in {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::fake::Fake;

    #[test]
    fn names() {
        assert!(check_name("gdrive").is_ok() && check_name("nas-2").is_ok());
        for bad in [
            "",
            "2x",
            "a/b",
            "A",
            "a-",
            "a b",
            "../x",
            "abcdefghijklmnopqrstuvwxyz",
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn env_and_sections() {
        assert!(check_env("AWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=b").is_ok());
        assert!(check_env("LD_PRELOAD=/x").is_err());
        assert!(check_env("AWS_ACCESS_KEY_ID=").is_err());
        assert!(check_section("type = drive\nscope = drive.file\ntoken = {\"a\":1}").is_ok());
        assert!(check_section("type = local").is_err());
        assert!(check_section("type = sftp\n[other]").is_err());
        assert!(check_section("Type = sftp").is_err());
    }

    #[test]
    fn merges_rclone_sections() {
        let old = "[a]\ntype = sftp\n\n[b]\ntype = drive\ntoken = x\n\n[c]\ntype = dropbox\n";
        let out = merge_rclone(old, "b", "type = drive\ntoken = y\n");
        assert_eq!(
            out,
            "[a]\ntype = sftp\n\n[c]\ntype = dropbox\n\n[b]\ntype = drive\ntoken = y\n"
        );
        assert_eq!(merge_rclone("", "n", "type = sftp"), "[n]\ntype = sftp\n");
    }

    #[test]
    fn never_replaces_a_key() {
        let mut f = Fake::default();
        f.files.insert(DIR.into(), String::new());
        let key = "ABCDE-FGHJK-LMNPQ-RSTUV-WXYZ2";
        assert!(write_secret(&mut f, "key", "nas", key).is_ok());
        f.files
            .insert(Path::new(DIR).join("backup-nas.key"), format!("{key}\n"));
        assert!(write_secret(&mut f, "key", "nas", key).is_ok());
        let other = "ZZZZZ-FGHJK-LMNPQ-RSTUV-WXYZ2";
        assert!(write_secret(&mut f, "key", "nas", other).is_err());
        assert!(write_secret(&mut f, "key", "../etc", key).is_err());
        assert!(write_secret(&mut f, "conf", "nas", key).is_err());
        assert_eq!(f.written.len(), 1);
    }
}
