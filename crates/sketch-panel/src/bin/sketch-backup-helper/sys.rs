//! What the helper does to the system, behind a trait so that the flows can be
//! tested with a fake.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub trait Sys {
    /// Runs `tool` (a name from [`tool_path`] or an absolute path) with
    /// `args`, feeding `stdin`; returns stdout, or stderr as the error.
    fn run(&mut self, tool: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String>;
    fn read(&self, path: &Path) -> Option<String>;
    fn exists(&self, path: &Path) -> bool;
    /// Writes a file readable by its owner only, through a temporary file
    /// and a rename, so a reader never sees half a file.
    fn write_private(&mut self, path: &Path, data: &[u8]) -> Result<(), String>;
    /// A new empty directory only root can enter.
    fn temp_dir(&mut self) -> Result<PathBuf, String>;
    fn remove_dir(&mut self, path: &Path);
}

/// Where a tool lives. Tools from packages that may not be in the system
/// profile are fixed at build time; the rest come from the running system,
/// so that they match its kernel module and TPM stack.
pub fn tool_path(name: &str) -> PathBuf {
    let pkg = match name {
        "lsblk" | "wipefs" | "sfdisk" | "mount" | "umount" => option_env!("SKETCH_TOOL_UTIL_LINUX"),
        "mkfs.vfat" => option_env!("SKETCH_TOOL_DOSFSTOOLS"),
        "mkfs.ext4" => option_env!("SKETCH_TOOL_E2FSPROGS"),
        _ => None,
    };
    match pkg {
        Some(dir) => Path::new(dir).join("bin").join(name),
        None => Path::new("/run/current-system/sw/bin").join(name),
    }
}

pub struct Real;

impl Sys for Real {
    fn run(&mut self, tool: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let path = if tool.starts_with('/') {
            PathBuf::from(tool)
        } else {
            tool_path(tool)
        };
        let mut child = Command::new(&path)
            .args(args)
            .env_clear()
            .env("PATH", "/run/current-system/sw/bin")
            .env("LC_ALL", "C")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(data)
                .map_err(|e| format!("{tool}: writing input: {e}"))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("{tool}: {e}"))?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            let last = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            Err(format!("{tool} failed: {}", last.trim()))
        }
    }

    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn write_private(&mut self, path: &Path, data: &[u8]) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = path.parent().ok_or("no parent directory")?;
        let name = path
            .file_name()
            .ok_or("no file name")?
            .to_string_lossy()
            .into_owned();
        let tmp = dir.join(format!(".{name}.{}", std::process::id()));
        let res = (|| {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)?;
            std::fs::File::open(dir)?.sync_all()
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res.map_err(|e| format!("{}: {e}", path.display()))
    }

    fn temp_dir(&mut self) -> Result<PathBuf, String> {
        use std::os::unix::fs::DirBuilderExt;
        let mut b = [0u8; 8];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b))
            .map_err(|e| format!("/dev/urandom: {e}"))?;
        let tag: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let dir = PathBuf::from(format!("/run/sketch-backup-helper-{tag}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(dir)
    }

    fn remove_dir(&mut self, path: &Path) {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[cfg(test)]
pub mod fake {
    //! A recording fake: commands are logged, answers are scripted by the
    //! first word of the command line.

    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    pub struct Fake {
        pub log: Vec<String>,
        /// Answers keyed by `tool arg1` (or `tool`); a missing key answers "".
        pub answers: HashMap<String, Result<Vec<u8>, String>>,
        pub files: HashMap<PathBuf, String>,
        pub written: HashMap<PathBuf, Vec<u8>>,
    }

    impl Fake {
        pub fn answer(&mut self, key: &str, out: Result<&str, &str>) {
            self.answers.insert(
                key.to_owned(),
                out.map(|s| s.as_bytes().to_vec()).map_err(str::to_owned),
            );
        }

        pub fn ran(&self, prefix: &str) -> bool {
            self.log.iter().any(|l| l.starts_with(prefix))
        }
    }

    impl Sys for Fake {
        fn run(
            &mut self,
            tool: &str,
            args: &[&str],
            stdin: Option<&[u8]>,
        ) -> Result<Vec<u8>, String> {
            let line = std::iter::once(tool)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ");
            let input = stdin.map(|s| format!(" <{}", String::from_utf8_lossy(s)));
            self.log
                .push(format!("{line}{}", input.unwrap_or_default()));
            let key2 = args.first().map(|a| format!("{tool} {a}"));
            key2.and_then(|k| self.answers.get(&k).cloned())
                .or_else(|| self.answers.get(tool).cloned())
                .unwrap_or(Ok(Vec::new()))
        }

        fn read(&self, path: &Path) -> Option<String> {
            self.files.get(path).cloned()
        }

        fn exists(&self, path: &Path) -> bool {
            self.files.contains_key(path)
        }

        fn write_private(&mut self, path: &Path, data: &[u8]) -> Result<(), String> {
            self.log.push(format!("write {}", path.display()));
            self.written.insert(path.to_owned(), data.to_vec());
            Ok(())
        }

        fn temp_dir(&mut self) -> Result<PathBuf, String> {
            Ok(PathBuf::from("/run/t"))
        }

        fn remove_dir(&mut self, path: &Path) {
            self.log.push(format!("rmdir {}", path.display()));
        }
    }
}
