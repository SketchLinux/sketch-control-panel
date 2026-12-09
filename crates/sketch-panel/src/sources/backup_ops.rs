//! What the Backup sheet changes: host settings in `hosts/<host>/panel.nix`
//! of the configuration flake, the system switch, the USB key stick, and new
//! targets. Steps that need root go through `sketch-backup-helper` under
//! `pkexec`; secrets go to it on standard input.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::AsyncWriteExt;

use super::backup::{Backup, Counts, system_tool};
use super::short_err;
use crate::nixedit;

/// The pool the distribution creates and unlocks from the ZFSKEY stick.
pub const POOL: &str = "rpool";
pub const SECRETS: &str = "/persist/secrets";

// ---------------------------------------------------------------- host files

#[derive(Debug, Clone)]
pub struct HostFiles {
    pub flake: PathBuf,
    pub host: String,
}

/// Names the user types for targets: also rclone remote names and part of
/// file names, so the helper checks the same rule.
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = (1..=12).contains(&name.len())
        && name.bytes().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err("a name is 1 to 12 characters: a-z, 0-9 and -, starting with a letter".into())
    }
}

impl HostFiles {
    pub fn new(b: &Backup) -> Result<Self, String> {
        let flake = b.host.flake.clone().ok_or(
            "no configuration flake found (set services.sketch-control-panel.panel.flakeLock)",
        )?;
        let host = b.host.name.clone();
        let host_ok = !host.is_empty()
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
        if !host_ok {
            return Err(format!("{host:?} is not a host name the flake can use"));
        }
        let path_ok = flake
            .to_str()
            .is_some_and(|p| !p.contains(['#', '?', ' ', '\n']));
        if !path_ok {
            return Err(format!(
                "{} cannot be used as a flake path",
                flake.display()
            ));
        }
        let files = Self { flake, host };
        if !files.default_nix().exists() {
            return Err(format!(
                "{} does not exist",
                files.show(&files.default_nix())
            ));
        }
        Ok(files)
    }

    fn dir(&self) -> PathBuf {
        self.flake.join("hosts").join(&self.host)
    }

    pub fn panel(&self) -> PathBuf {
        self.dir().join("panel.nix")
    }

    fn default_nix(&self) -> PathBuf {
        self.dir().join("default.nix")
    }

    /// A path relative to the flake, for messages.
    pub fn show(&self, p: &Path) -> String {
        p.strip_prefix(&self.flake)
            .unwrap_or(p)
            .display()
            .to_string()
    }
}

/// One attribute to set in panel.nix.
#[derive(Debug, Clone)]
pub struct Edit {
    pub path: Vec<String>,
    pub value: String,
}

fn counts_value(names: [&str; 3], c: Counts) -> String {
    let inner: Vec<String> = names
        .iter()
        .zip(c)
        .map(|(n, v)| format!("{n} = {v};"))
        .collect();
    format!("{{ {} }}", inner.join(" "))
}

pub fn local_keep_edit(c: Counts) -> Edit {
    Edit {
        path: vec!["sketch".into(), "snapshots".into(), "keep".into()],
        value: format!(
            "lib.mkForce {}",
            counts_value(["hourly", "daily", "weekly"], c)
        ),
    }
}

/// `restic forget` flags for daily, weekly and monthly counts.
pub fn keep_flags(c: Counts) -> Vec<String> {
    ["daily", "weekly", "monthly"]
        .iter()
        .zip(c)
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("--keep-{k} {n}"))
        .collect()
}

fn nix_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|i| nixedit::string(i)).collect();
    format!("[ {} ]", inner.join(" "))
}

fn target_path(name: &str, attr: Option<&str>) -> Vec<String> {
    let mut p: Vec<String> = ["services", "sketch-backup", "targets", name]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    p.extend(attr.map(str::to_owned));
    p
}

pub fn remote_keep_edit(target: &str, c: Counts) -> Edit {
    Edit {
        path: target_path(target, Some("keep")),
        value: format!("lib.mkForce {}", nix_list(&keep_flags(c))),
    }
}

/// panel.nix after `edits`, from its current text (or a new file).
pub fn plan_panel(old: Option<&str>, edits: &[Edit]) -> Result<String, String> {
    let mut text = nixedit::ensure_lib(old.unwrap_or(nixedit::NEW_FILE))?;
    for e in edits {
        let path: Vec<&str> = e.path.iter().map(String::as_str).collect();
        text = nixedit::set(&text, &path, &e.value)?;
    }
    Ok(text)
}

fn read_opt(p: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Parses `text` with nix-instantiate, which also finds names set twice.
fn check_nix(text: &str, what: &str) -> Result<(), String> {
    let out = std::process::Command::new(system_tool("nix-instantiate"))
        .args(["--parse", "-E", text])
        .stdout(Stdio::null())
        .output()
        .map_err(|e| format!("cannot check {what}: nix-instantiate: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .find(|l| l.contains("error"))
            .unwrap_or("parse error");
        Err(format!(
            "the edited {what} would not be valid Nix: {}",
            line.trim()
        ))
    }
}

/// Writes `text` to `path` through a temporary file in the same directory,
/// keeping the permissions of the file it replaces.
fn replace_file(path: &Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("no directory")?;
    let name = path.file_name().ok_or("no file name")?.to_string_lossy();
    let tmp = dir.join(format!(".{name}.panel-{}", std::process::id()));
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if let Ok(meta) = std::fs::metadata(path) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("{}: {e}", path.display()))
}

/// The new texts of panel.nix and default.nix (when it changes), checked.
fn plan_files(files: &HostFiles, edits: &[Edit]) -> Result<Vec<(PathBuf, String, bool)>, String> {
    let panel = files.panel();
    let old = read_opt(&panel)?;
    let new_panel = plan_panel(old.as_deref(), edits)?;
    check_nix(&new_panel, &files.show(&panel))?;
    let mut out = vec![(panel, new_panel, old.is_none())];
    let default = files.default_nix();
    let old_default =
        std::fs::read_to_string(&default).map_err(|e| format!("{}: {e}", files.show(&default)))?;
    let new_default = nixedit::ensure_import(&old_default, "./panel.nix")
        .map_err(|e| format!("{}: {e}", files.show(&default)))?;
    if new_default != old_default {
        check_nix(&new_default, &files.show(&default))?;
        out.push((default, new_default, false));
    }
    Ok(out)
}

fn write_planned(
    files: &HostFiles,
    planned: Vec<(PathBuf, String, bool)>,
) -> Result<String, String> {
    let mut written = Vec::new();
    for (path, text, new) in planned {
        replace_file(&path, &text)?;
        // A flake in git sees only files git knows about.
        if new && files.flake.join(".git").exists() {
            let rel = files.show(&path);
            let _ = std::process::Command::new(system_tool("git"))
                .arg("-C")
                .arg(&files.flake)
                .args(["add", "--intent-to-add", "--", &rel])
                .output();
        }
        written.push(files.show(&path));
    }
    Ok(format!("wrote {}", written.join(" and ")))
}

/// Applies `edits` to panel.nix and makes default.nix import it.
pub async fn write_settings(files: HostFiles, edits: Vec<Edit>) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        let planned = plan_files(&files, &edits)?;
        write_planned(&files, planned)
    })
    .await
    .map_err(short_err)?
}

fn last_line(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let l = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    l.trim().chars().take(140).collect()
}

/// Builds the host's system as the user, then switches to it as root.
pub async fn rebuild(files: HostFiles) -> Result<String, String> {
    let attr = format!(
        "{}#nixosConfigurations.{}.config.system.build.toplevel",
        files.flake.display(),
        files.host
    );
    let out = tokio::process::Command::new(system_tool("nix"))
        .args(["build", "--no-link", "--print-out-paths", &attr])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("nix build: {e}"))?;
    if !out.status.success() {
        return Err(format!("build failed: {}", last_line(&out.stderr)));
    }
    let path = last_line(&out.stdout);
    helper(&["switch", &path], None).await.map_err(|(_, e)| e)?;
    Ok("switched to the new system".into())
}

// -------------------------------------------------------------------- helper

/// Runs `pkexec sketch-backup-helper <args>`; the helper sits next to this
/// binary. Returns its message, or its exit code and error.
pub async fn helper(args: &[&str], stdin: Option<&str>) -> Result<String, (i32, String)> {
    let fail = |e: String| (1, e);
    let exe = std::env::current_exe().map_err(|e| fail(short_err(e)))?;
    let path = exe
        .parent()
        .map(|d| d.join("sketch-backup-helper"))
        .filter(|p| p.exists())
        .ok_or_else(|| fail("sketch-backup-helper is not installed".into()))?;
    let pkexec = if Path::new("/run/wrappers/bin/pkexec").exists() {
        "/run/wrappers/bin/pkexec"
    } else {
        "pkexec"
    };
    let mut child = tokio::process::Command::new(pkexec)
        .arg(&path)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("pkexec: {e}")))?;
    if let Some(mut pipe) = child.stdin.take() {
        if let Some(data) = stdin {
            pipe.write_all(data.as_bytes())
                .await
                .map_err(|e| fail(format!("helper input: {e}")))?;
        }
        drop(pipe);
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| fail(short_err(e)))?;
    match out.status.code() {
        Some(0) => Ok(last_line(&out.stdout)),
        // pkexec: the dialog was dismissed, or polkit said no.
        Some(126) | Some(127) => Err((126, "not authorized".into())),
        code => Err((code.unwrap_or(1), last_line(&out.stderr))),
    }
}

// --------------------------------------------------------------------- disks

#[derive(Debug, Clone, PartialEq)]
pub struct RemovableDisk {
    pub path: String,
    pub model: String,
    pub size: u64,
    /// Has a vfat partition labelled ZFSKEY.
    pub has_key: bool,
    pub mounted: bool,
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

impl RemovableDisk {
    pub fn describe(&self) -> String {
        let model = if self.model.is_empty() {
            "disk"
        } else {
            &self.model
        };
        format!("{model} · {} · {}", gib(self.size), self.path)
    }
}

fn whole_removable_name(path: &str) -> bool {
    let Some(name) = path.strip_prefix("/dev/") else {
        return false;
    };
    if let Some(r) = name.strip_prefix("sd") {
        (1..=2).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_lowercase())
    } else if let Some(r) = name.strip_prefix("mmcblk") {
        (1..=2).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_digit())
    } else {
        false
    }
}

/// Removable whole disks in `lsblk --json` output, without pool disks.
pub fn parse_disks(json: &str) -> Vec<RemovableDisk> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let flag = |x: &serde_json::Value| {
        x.as_bool()
            .unwrap_or_else(|| x.as_str() == Some("1") || x.as_u64() == Some(1))
    };
    let mounted = |x: &serde_json::Value| {
        x["mountpoints"]
            .as_array()
            .is_some_and(|a| a.iter().any(|m| m.as_str().is_some_and(|s| !s.is_empty())))
    };
    let mut out = Vec::new();
    for d in v["blockdevices"].as_array().into_iter().flatten() {
        let path = d["path"].as_str().unwrap_or_default();
        let removable = flag(&d["rm"]) || flag(&d["hotplug"]) || d["tran"].as_str() == Some("usb");
        if d["type"].as_str() != Some("disk") || !removable || !whole_removable_name(path) {
            continue;
        }
        let kids: Vec<&serde_json::Value> =
            d["children"].as_array().into_iter().flatten().collect();
        let zfs = std::iter::once(d)
            .chain(kids.iter().copied())
            .any(|x| x["fstype"].as_str() == Some("zfs_member"));
        let size = d["size"]
            .as_u64()
            .or_else(|| d["size"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(0);
        if zfs || size == 0 {
            continue;
        }
        let model = [d["vendor"].as_str(), d["model"].as_str()]
            .iter()
            .flatten()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(RemovableDisk {
            path: path.to_owned(),
            model,
            size,
            has_key: kids.iter().any(|k| {
                k["label"].as_str() == Some("ZFSKEY") && k["fstype"].as_str() == Some("vfat")
            }),
            mounted: mounted(d) || kids.iter().any(|k| mounted(k)),
        });
    }
    out
}

pub async fn removable_disks() -> Result<Vec<RemovableDisk>, String> {
    let out = tokio::process::Command::new(system_tool("lsblk"))
        .args(["--json", "--bytes", "--output"])
        .arg("NAME,PATH,SIZE,TYPE,TRAN,RM,HOTPLUG,LABEL,FSTYPE,MOUNTPOINTS,MODEL,VENDOR")
        .output()
        .await
        .map_err(|e| format!("lsblk: {e}"))?;
    if !out.status.success() {
        return Err(format!("lsblk: {}", last_line(&out.stderr)));
    }
    Ok(parse_disks(&String::from_utf8_lossy(&out.stdout)))
}

#[derive(Debug, Clone)]
pub enum UsbOutcome {
    Written(String),
    /// The stick has no ZFSKEY partition; erasing it needs a confirmation.
    NeedsErase,
}

/// Exit code of the helper for "no ZFSKEY partition, erase not confirmed".
const NEEDS_ERASE: i32 = 3;

pub async fn usb_key(
    disk: String,
    erase: Option<u64>,
    passphrase: String,
) -> Result<UsbOutcome, String> {
    let size = erase.map(|s| s.to_string());
    let mut args = vec!["usb-key", disk.as_str(), POOL];
    if let Some(s) = &size {
        args.extend(["--erase", s.as_str()]);
    }
    match helper(&args, Some(&passphrase)).await {
        Ok(m) => Ok(UsbOutcome::Written(m)),
        Err((NEEDS_ERASE, _)) => Ok(UsbOutcome::NeedsErase),
        Err((_, e)) => Err(e),
    }
}

// ------------------------------------------------------------------- targets

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Disk,
    Sftp,
    S3,
    Proton,
    Google,
    OneDrive,
    Dropbox,
}

/// One typed field: label, hidden while typed, example.
pub type FieldSpec = (&'static str, bool, &'static str);

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Disk,
        Kind::Sftp,
        Kind::S3,
        Kind::Proton,
        Kind::Google,
        Kind::OneDrive,
        Kind::Dropbox,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Disk => "USB DISK",
            Kind::Sftp => "SFTP",
            Kind::S3 => "S3",
            Kind::Proton => "PROTON",
            Kind::Google => "GOOGLE",
            Kind::OneDrive => "ONEDRIVE",
            Kind::Dropbox => "DROPBOX",
        }
    }

    pub fn sub(self) -> &'static str {
        match self {
            Kind::Disk => "erased, local",
            Kind::Sftp => "another machine",
            Kind::S3 => "any S3 service",
            Kind::Proton => "user + 2FA",
            _ => "sign in",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Disk => "usb",
            Kind::Sftp => "nas",
            Kind::S3 => "s3",
            Kind::Proton => "proton",
            Kind::Google => "gdrive",
            Kind::OneDrive => "onedrive",
            Kind::Dropbox => "dropbox",
        }
    }

    pub fn preset(self) -> Option<&'static str> {
        match self {
            Kind::Proton => Some("proton-drive"),
            Kind::Google => Some("google-drive"),
            Kind::OneDrive => Some("onedrive"),
            Kind::Dropbox => Some("dropbox"),
            _ => None,
        }
    }

    /// The provider argument of `sketch-signin` for web sign-in.
    pub fn web(self) -> Option<&'static str> {
        match self {
            Kind::Google => Some("google-drive"),
            Kind::OneDrive => Some("onedrive"),
            Kind::Dropbox => Some("dropbox"),
            _ => None,
        }
    }

    pub fn site(self) -> &'static str {
        match self {
            Kind::Google => "accounts.google.com",
            Kind::OneDrive => "login.microsoftonline.com",
            Kind::Dropbox => "www.dropbox.com",
            _ => "",
        }
    }

    pub fn fields(self) -> &'static [FieldSpec] {
        match self {
            Kind::Sftp => &[
                ("HOST", false, "nas.local or nas.local:2222"),
                ("USER", false, "backup"),
                ("FOLDER", false, "/srv/backup"),
                ("PASSWORD", true, ""),
            ],
            Kind::S3 => &[
                ("ENDPOINT", false, "https://s3.example.com"),
                ("BUCKET", false, "sketch-backups"),
                ("ACCESS KEY", false, ""),
                ("SECRET KEY", true, ""),
            ],
            Kind::Proton => &[
                ("PROTON USER NAME", false, "you@proton.me"),
                ("PASSWORD", true, ""),
                ("2FA CODE", false, "if you use one"),
            ],
            _ => &[],
        }
    }
}

/// A target to add, as entered on the sheet.
#[derive(Debug, Clone)]
pub struct NewTarget {
    pub name: String,
    pub kind: Kind,
    pub fields: [String; 4],
    /// For [`Kind::Disk`]: the disk and the size the user confirmed.
    pub disk: Option<(String, u64)>,
    /// For web sign-in: the rclone remote, made by [`web_signin`].
    pub section: Option<String>,
    pub keep: Counts,
    pub key: String,
    pub host: String,
    /// `(dataset, mountpoint)` to back up through snapshots.
    pub datasets: Vec<(String, String)>,
}

fn chars_ok(s: &str, extra: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// Checks what the user typed; returns the problem in sheet words.
pub fn check_target(t: &NewTarget) -> Result<(), String> {
    check_name(&t.name)?;
    let f = &t.fields;
    match t.kind {
        Kind::Disk => {
            if t.disk.is_none() {
                return Err("choose a disk".into());
            }
        }
        Kind::Sftp => {
            if !chars_ok(&f[0], ".-:") || f[0].starts_with('-') {
                return Err("the host is a name or address, with :port if needed".into());
            }
            if !chars_ok(&f[1], "._-") || f[1].starts_with('-') {
                return Err("the user name has letters, digits, . _ and - only".into());
            }
            if !chars_ok(&f[2], "/._-") || f[2].split('/').any(|p| p == "..") {
                return Err("the folder has letters, digits, / . _ and - only".into());
            }
            if f[3].is_empty() {
                return Err("type the password".into());
            }
        }
        Kind::S3 => {
            let host = f[0].strip_prefix("https://").unwrap_or("");
            if !chars_ok(host.trim_end_matches('/'), ".-:") {
                return Err("the endpoint is https:// and a host name".into());
            }
            if !(3..=63).contains(&f[1].len())
                || !f[1]
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
            {
                return Err("the bucket name has a-z, 0-9, . and - only".into());
            }
            if !chars_ok(&f[2], "/+=") || !chars_ok(&f[3], "/+=") {
                return Err("type the access key and the secret key".into());
            }
        }
        Kind::Proton => {
            if f[0].is_empty() || f[0].chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err("type the Proton user name".into());
            }
            if f[1].is_empty() {
                return Err("type the Proton password".into());
            }
            if !f[2].is_empty() && !(f[2].len() == 6 && f[2].chars().all(|c| c.is_ascii_digit())) {
                return Err("the 2FA code has 6 digits".into());
            }
        }
        Kind::Google | Kind::OneDrive | Kind::Dropbox => {
            if t.section.is_none() {
                return Err("sign in first".into());
            }
        }
    }
    if t.keep == [0, 0, 0] {
        return Err("keep at least one remote copy".into());
    }
    if t.key.len() < 20 {
        return Err("no recovery key".into());
    }
    Ok(())
}

pub fn disk_mount(name: &str) -> String {
    format!("/mnt/backup-{name}")
}

pub fn repository(t: &NewTarget) -> String {
    let f = &t.fields;
    match t.kind {
        Kind::Disk => format!("{}/restic", disk_mount(&t.name)),
        Kind::Sftp => format!(
            "rclone:{}:{}/{}",
            t.name,
            f[2].trim_end_matches('/'),
            t.host
        ),
        Kind::S3 => format!("s3:{}/{}/{}", f[0].trim_end_matches('/'), f[1], t.host),
        _ => format!("rclone:{}:Sketch/{}", t.name, t.host),
    }
}

fn uses_rclone(k: Kind) -> bool {
    !matches!(k, Kind::Disk | Kind::S3)
}

/// The settings a new target writes into panel.nix.
pub fn target_edits(t: &NewTarget) -> Vec<Edit> {
    let s = nixedit::string;
    let mut lines = vec!["{".to_owned()];
    if let Some(p) = t.kind.preset() {
        lines.push(format!("  preset = {};", s(p)));
    }
    lines.push(format!("  repository = {};", s(&repository(t))));
    lines.push(format!(
        "  passwordFile = {};",
        s(&format!("{SECRETS}/backup-{}.key", t.name))
    ));
    if uses_rclone(t.kind) {
        lines.push(format!(
            "  rcloneConfigFile = {};",
            s(&format!("{SECRETS}/rclone.conf"))
        ));
    }
    if t.kind == Kind::S3 {
        lines.push(format!(
            "  environmentFile = {};",
            s(&format!("{SECRETS}/backup-{}.env", t.name))
        ));
    }
    if t.datasets.is_empty() {
        lines.push(format!("  paths = {};", nix_list(&["/home".to_owned()])));
    } else {
        lines.push("  zfsDatasets = [".into());
        for (name, mp) in &t.datasets {
            lines.push(format!(
                "    {{ name = {}; mountpoint = {}; }}",
                s(name),
                s(mp)
            ));
        }
        lines.push("  ];".into());
    }
    lines.push(format!("  keep = {};", nix_list(&keep_flags(t.keep))));
    lines.push("}".into());
    let mut edits = vec![Edit {
        path: target_path(&t.name, None),
        value: lines.join("\n"),
    }];
    if t.kind == Kind::Disk {
        edits.push(Edit {
            path: vec!["fileSystems".into(), disk_mount(&t.name)],
            value: [
                "{".to_owned(),
                format!(
                    "  device = {};",
                    s(&format!("/dev/disk/by-label/SKB-{}", t.name))
                ),
                format!("  fsType = {};", s("ext4")),
                "  # Mounted when a backup runs; a missing disk fails that run only.".into(),
                format!(
                    "  options = {};",
                    nix_list(
                        &[
                            "noauto",
                            "nofail",
                            "x-systemd.automount",
                            "x-systemd.idle-timeout=10min",
                            "x-systemd.device-timeout=5s",
                        ]
                        .map(str::to_owned)
                    )
                ),
                "}".into(),
            ]
            .join("\n"),
        });
    }
    edits
}

/// A fresh recovery key: 30 characters from a 32-letter alphabet without
/// look-alikes (150 bits), in groups of five.
pub fn recovery_key() -> Result<String, String> {
    const ABC: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut b = [0u8; 30];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b))
        .map_err(|e| format!("/dev/urandom: {e}"))?;
    let chars: Vec<char> = b
        .iter()
        .map(|x| char::from(ABC[usize::from(x % 32)]))
        .collect();
    Ok(chars
        .chunks(5)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-"))
}

/// A private directory under the runtime directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, String> {
        use std::os::unix::fs::DirBuilderExt;
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or("XDG_RUNTIME_DIR is not set")?;
        let tag = recovery_key()?.replace('-', "");
        let dir = base.join(format!("sketch-panel-{}", &tag[..12]));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    fn conf(&self) -> PathBuf {
        self.0.join("rclone.conf")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn rclone(
    args: &[&str],
    env: &[(&str, &str)],
    stdin: Option<&str>,
) -> Result<String, String> {
    let mut child = tokio::process::Command::new("rclone")
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("rclone: {e}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        if let Some(data) = stdin {
            pipe.write_all(data.as_bytes())
                .await
                .map_err(|e| format!("rclone: {e}"))?;
        }
        drop(pipe);
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| format!("rclone: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(last_line(&out.stderr))
    }
}

async fn obscure(secret: &str) -> Result<String, String> {
    Ok(rclone(&["obscure", "-"], &[], Some(secret))
        .await?
        .trim()
        .to_owned())
}

/// The `key = value` lines of `[name]` in an rclone.conf.
fn section_of(conf: &str, name: &str) -> Option<String> {
    let mut inside = false;
    let mut lines = Vec::new();
    for l in conf.lines() {
        let t = l.trim();
        if t.starts_with('[') && t.ends_with(']') {
            inside = &t[1..t.len() - 1] == name;
            continue;
        }
        if inside && !t.is_empty() {
            lines.push(t.to_owned());
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Signs in to the remote with a temporary config and checks that it lists;
/// returns the remote's section with any tokens rclone saved.
async fn sign_in_typed(
    name: &str,
    mut section: String,
    env: &[(&str, &str)],
) -> Result<String, String> {
    let scratch = Scratch::new()?;
    let conf = scratch.conf();
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&conf)
            .map_err(|e| format!("{}: {e}", conf.display()))?;
        f.write_all(format!("[{name}]\n{section}\n").as_bytes())
            .map_err(short_err)?;
    }
    let conf_s = conf.to_string_lossy().into_owned();
    let remote = format!("{name}:");
    rclone(
        &[
            "lsd",
            &remote,
            "--config",
            &conf_s,
            "--contimeout",
            "20s",
            "--timeout",
            "60s",
            "--low-level-retries",
            "1",
            "--retries",
            "1",
        ],
        env,
        None,
    )
    .await
    .map_err(|e| format!("could not sign in: {e}"))?;
    if let Some(saved) = std::fs::read_to_string(&conf)
        .ok()
        .and_then(|c| section_of(&c, name))
    {
        section = saved;
    }
    Ok(section)
}

fn token_json(out: &str) -> Result<String, String> {
    let body = out
        .split("--->")
        .nth(1)
        .and_then(|r| r.split("<---").next())
        .unwrap_or(out)
        .trim();
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "the sign-in returned no token".to_owned())?;
    if v["access_token"].as_str().is_none_or(str::is_empty) {
        return Err("the sign-in returned no token".into());
    }
    serde_json::to_string(&v).map_err(short_err)
}

/// OneDrive's rclone remote needs the drive id and type; Microsoft Graph
/// gives them for the token's own drive.
async fn onedrive_drive(token: &str) -> Result<(String, String), String> {
    let v: serde_json::Value = serde_json::from_str(token).map_err(short_err)?;
    let access = v["access_token"].as_str().unwrap_or_default();
    let config = format!(
        "url = \"https://graph.microsoft.com/v1.0/me/drive\"\nheader = \"Authorization: Bearer {access}\"\n"
    );
    let mut child = tokio::process::Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "30",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(config.as_bytes()).await.map_err(short_err)?;
        drop(pipe);
    }
    let out = child.wait_with_output().await.map_err(short_err)?;
    if !out.status.success() {
        return Err(format!(
            "OneDrive did not name the drive: {}",
            last_line(&out.stderr)
        ));
    }
    let d: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(short_err)?;
    match (d["id"].as_str(), d["driveType"].as_str()) {
        (Some(id), Some(ty)) if chars_ok(id, "!-_.") && chars_ok(ty, "") => {
            Ok((id.to_owned(), ty.to_owned()))
        }
        _ => Err("OneDrive did not name the drive".into()),
    }
}

/// Opens the provider's sign-in page in the sandboxed window and returns the
/// rclone remote for the token it gives.
pub async fn web_signin(kind: Kind) -> Result<String, String> {
    let provider = kind
        .web()
        .ok_or("this target does not sign in on a web page")?;
    let exe = std::env::current_exe().map_err(short_err)?;
    let signin = exe
        .parent()
        .map(|d| d.join("sketch-signin"))
        .filter(|p| p.exists())
        .ok_or("sketch-signin is not installed")?;
    let out = tokio::process::Command::new(signin)
        .arg(provider)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("sketch-signin: {e}"))?;
    if !out.status.success() {
        let e = last_line(&out.stderr);
        return Err(if e.is_empty() {
            "sign-in closed".into()
        } else {
            e
        });
    }
    let token = token_json(&String::from_utf8_lossy(&out.stdout))?;
    Ok(match kind {
        Kind::Google => format!("type = drive\nscope = drive.file\ntoken = {token}"),
        Kind::OneDrive => {
            let (id, ty) = onedrive_drive(&token).await?;
            format!("type = onedrive\ntoken = {token}\ndrive_id = {id}\ndrive_type = {ty}")
        }
        _ => format!("type = dropbox\ntoken = {token}"),
    })
}

async fn credentials(t: &NewTarget) -> Result<Option<(String, String)>, String> {
    let f = &t.fields;
    Ok(match t.kind {
        Kind::Disk => None,
        Kind::S3 => Some((
            "env".into(),
            format!("AWS_ACCESS_KEY_ID={}\nAWS_SECRET_ACCESS_KEY={}", f[2], f[3]),
        )),
        Kind::Sftp => {
            let (host, port) = match f[0].rsplit_once(':') {
                Some((h, p)) if p.parse::<u16>().is_ok() => (h, p),
                _ => (f[0].as_str(), "22"),
            };
            let pass = obscure(&f[3]).await?;
            let section = format!(
                "type = sftp\nhost = {host}\nport = {port}\nuser = {}\npass = {pass}",
                f[1]
            );
            Some(("rclone".into(), sign_in_typed(&t.name, section, &[]).await?))
        }
        Kind::Proton => {
            let pass = obscure(&f[1]).await?;
            let section = format!("type = protondrive\nusername = {}\npassword = {pass}", f[0]);
            let env: Vec<(&str, &str)> = if f[2].is_empty() {
                Vec::new()
            } else {
                vec![("RCLONE_PROTONDRIVE_2FA", f[2].as_str())]
            };
            Some((
                "rclone".into(),
                sign_in_typed(&t.name, section, &env).await?,
            ))
        }
        _ => Some(("rclone".into(), t.section.clone().ok_or("sign in first")?)),
    })
}

/// Adds a target: checks the credentials, saves the secrets, erases the disk
/// if it is one, and writes the settings. The rebuild is a separate step.
pub async fn add_target(files: HostFiles, t: NewTarget) -> Result<String, String> {
    check_target(&t)?;
    // Plan the file edits first: a file the panel cannot edit stops here,
    // before anything is saved or erased.
    let edits = target_edits(&t);
    let check = (files.clone(), edits.clone());
    tokio::task::spawn_blocking(move || plan_files(&check.0, &check.1))
        .await
        .map_err(short_err)??;

    let creds = credentials(&t).await?;
    let err = |(_, e): (i32, String)| e;
    helper(&["secret", "key", &t.name], Some(&t.key))
        .await
        .map_err(err)?;
    match &creds {
        Some((kind, body)) if kind == "rclone" => {
            helper(&["rclone", &t.name], Some(body))
                .await
                .map_err(err)?;
        }
        Some((_, body)) => {
            helper(&["secret", "env", &t.name], Some(body))
                .await
                .map_err(err)?;
        }
        None => {}
    }
    if let Some((disk, size)) = &t.disk {
        helper(&["backup-disk", disk, &size.to_string(), &t.name], None)
            .await
            .map_err(err)?;
    }
    write_settings(files, edits).await?;
    Ok(format!("added {}; rebuild to start it", t.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(kind: Kind) -> NewTarget {
        NewTarget {
            name: "nas".into(),
            kind,
            fields: [
                "nas.local:2222".into(),
                "backup".into(),
                "/srv/backup".into(),
                "pw".into(),
            ],
            disk: None,
            section: None,
            keep: [7, 4, 0],
            key: "ABCDE-FGHJK-LMNPQ-RSTUV-WXYZ2-ABCDE".into(),
            host: "box".into(),
            datasets: vec![("rpool/safe/home".into(), "/home".into())],
        }
    }

    #[test]
    fn writes_retention_into_a_new_panel_file() -> Result<(), String> {
        let text = plan_panel(
            None,
            &[
                local_keep_edit([24, 14, 8]),
                remote_keep_edit("nas", [7, 4, 6]),
            ],
        )?;
        assert!(text.contains(
            "  sketch.snapshots.keep = lib.mkForce { hourly = 24; daily = 14; weekly = 8; };\n"
        ));
        assert!(text.contains("  services.sketch-backup.targets.nas.keep = lib.mkForce [ \"--keep-daily 7\" \"--keep-weekly 4\" \"--keep-monthly 6\" ];\n"));
        // Writing again changes the value in place.
        let again = plan_panel(Some(&text), &[local_keep_edit([1, 2, 3])])?;
        assert_eq!(again.matches("sketch.snapshots.keep").count(), 1);
        assert!(again.contains("{ hourly = 1; daily = 2; weekly = 3; }"));
        Ok(())
    }

    #[test]
    fn keeps_the_users_own_settings() -> Result<(), String> {
        let mine = "{ config, ... }:\n{\n  # mine\n  programs.git.enable = true;\n}\n";
        let text = plan_panel(Some(mine), &[local_keep_edit([0, 7, 0])])?;
        assert!(
            text.starts_with("{ lib, config, ... }:\n{\n  # mine\n  programs.git.enable = true;\n")
        );
        Ok(())
    }

    #[test]
    fn new_targets() -> Result<(), String> {
        let t = target(Kind::Sftp);
        check_target(&t)?;
        assert_eq!(repository(&t), "rclone:nas:/srv/backup/box");
        let text = plan_panel(None, &target_edits(&t))?;
        assert!(text.contains("  services.sketch-backup.targets.nas = {\n    repository = \"rclone:nas:/srv/backup/box\";\n"));
        assert!(text.contains("    zfsDatasets = [\n      { name = \"rpool/safe/home\"; mountpoint = \"/home\"; }\n    ];\n"));

        let mut d = target(Kind::Disk);
        d.name = "usb".into();
        assert!(check_target(&d).is_err(), "no disk chosen");
        d.disk = Some(("/dev/sdb".into(), 1));
        check_target(&d)?;
        let text = plan_panel(None, &target_edits(&d))?;
        assert!(text.contains("fileSystems.\"/mnt/backup-usb\" = {"));
        assert!(text.contains("repository = \"/mnt/backup-usb/restic\";"));
        Ok(())
    }

    #[test]
    fn checks_typed_fields() {
        let mut t = target(Kind::Sftp);
        t.fields[2] = "/srv/../etc".into();
        assert!(check_target(&t).is_err());
        let mut t = target(Kind::Sftp);
        t.fields[0] = "-oProxyCommand=x".into();
        assert!(check_target(&t).is_err());
        let mut t = target(Kind::S3);
        t.fields = ["http://s3".into(), "b".into(), "k".into(), "s".into()];
        assert!(check_target(&t).is_err());
        let mut t = target(Kind::Google);
        assert!(check_target(&t).is_err(), "not signed in");
        t.section = Some("type = drive".into());
        t.keep = [0, 0, 0];
        assert!(check_target(&t).is_err(), "nothing kept");
        assert!(check_name("Nas").is_err() && check_name("thirteen-long").is_err());
    }

    #[test]
    fn lists_removable_disks_only() {
        let json = r#"{"blockdevices":[
          {"name":"nvme0n1","path":"/dev/nvme0n1","size":1000,"type":"disk","rm":false,"hotplug":false,"tran":"nvme","children":[{"fstype":"zfs_member"}]},
          {"name":"sda","path":"/dev/sda","size":"64000000000","type":"disk","rm":"1","tran":"usb","vendor":"Acme ","model":"Stick",
           "children":[{"path":"/dev/sda1","label":"ZFSKEY","fstype":"vfat","mountpoints":["/run/media/u/ZFSKEY"]}]},
          {"name":"sdb","path":"/dev/sdb","size":8,"type":"disk","tran":"usb","children":[{"fstype":"zfs_member"}]}
        ]}"#;
        let d = parse_disks(json);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].describe(), "Acme Stick · 64.0 GB · /dev/sda");
        assert!(d[0].has_key && d[0].mounted);
    }

    #[test]
    fn reads_tokens_and_sections() {
        let out = "Paste the following into your remote machine --->\n{\"access_token\":\"a\",\"expiry\":\"x\"}\n<---End paste\n";
        assert_eq!(
            token_json(out).ok().as_deref(),
            Some("{\"access_token\":\"a\",\"expiry\":\"x\"}")
        );
        assert!(token_json("nothing").is_err());
        let conf = "[a]\ntype = sftp\n\n[p]\ntype = protondrive\nclient_uid = u\n";
        assert_eq!(
            section_of(conf, "p").as_deref(),
            Some("type = protondrive\nclient_uid = u")
        );
        let key = recovery_key().unwrap_or_default();
        assert_eq!(key.len(), 35);
        assert_eq!(key.matches('-').count(), 5);
    }
}
