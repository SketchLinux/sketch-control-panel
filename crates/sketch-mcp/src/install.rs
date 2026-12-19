//! Registers `sketch-control-panel` with Claude Code, Codex, Pi, and Antigravity.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, bail};
use clap::ValueEnum;
use sketch_core::SERVER_NAME;
use tokio::process::Command;
use toml_edit::{Array, DocumentMut, Item, Table, Value};

const CODEX_STARTUP_TIMEOUT_SEC: i64 = 20;
const CODEX_TOOL_TIMEOUT_SEC: i64 = 300;
const PI_TOOL_TIMEOUT_SEC: u64 = 300;
const PI_EXPOSURE_MODE: &str = "deferred";
const PI_SERVER_DESCRIPTION: &str = "Operator-gated Wayland/niri computer use (host or nested workspaces), AT-SPI accessibility, virtual camera, and live voice";

/// Target coding agent(s) for MCP registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Clients {
    Claude,
    Codex,
    Pi,
    Antigravity,
    All,
}

/// Configuration for `sketchctl mcp install`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    pub command: PathBuf,
    pub clients: Clients,
    pub dry_run: bool,
}

/// Summary of updated and skipped MCP registrations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub changes: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstallEnv {
    pub home: PathBuf,
    pub claude_config_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub pi_agent_dir: Option<PathBuf>,
    pub gemini_config_dir: Option<PathBuf>,
    pub path: Option<OsString>,
}

impl InstallEnv {
    pub fn from_process() -> anyhow::Result<Self> {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        Ok(Self {
            home: var("HOME").context("HOME is not set")?.into(),
            claude_config_dir: var("CLAUDE_CONFIG_DIR").map(Into::into),
            codex_home: var("CODEX_HOME").map(Into::into),
            pi_agent_dir: var("PI_CODING_AGENT_DIR").map(Into::into),
            gemini_config_dir: var("GEMINI_CONFIG_DIR").map(Into::into),
            path: var("PATH"),
        })
    }

    fn find_program(&self, name: &str) -> Option<PathBuf> {
        let path = self.path.as_deref()?;
        std::env::split_paths(path)
            .map(|dir| dir.join(name))
            .find(|p| {
                fs::metadata(p).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            })
    }
}

fn serve_args_for(client_name: &str) -> [&str; 3] {
    ["mcp", "--client", client_name]
}

/// Resolves the running binary, preferring a stable `PATH` entry pointing to the same inode.
pub fn default_command() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot locate running executable")?;
    Ok(stable_command(&exe, std::env::var_os("PATH").as_deref()))
}

fn stable_command(command: &Path, path: Option<&OsStr>) -> PathBuf {
    let (Some(name), Some(path), Ok(target)) =
        (command.file_name(), path, fs::canonicalize(command))
    else {
        return command.to_owned();
    };
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|cand| cand.is_absolute() && fs::canonicalize(cand).is_ok_and(|c| c == target))
        .unwrap_or_else(|| command.to_owned())
}

pub async fn install(options: &InstallOptions) -> anyhow::Result<InstallReport> {
    install_with_env(options, &InstallEnv::from_process()?).await
}

pub async fn install_with_env(
    options: &InstallOptions,
    env: &InstallEnv,
) -> anyhow::Result<InstallReport> {
    let abs = std::path::absolute(&options.command)
        .with_context(|| format!("cannot resolve {}", options.command.display()))?;
    let Some(cmd_str) = abs.to_str() else {
        bail!("{} is not valid UTF-8", abs.display());
    };

    let mut report = InstallReport::default();
    if matches!(options.clients, Clients::Claude | Clients::All) {
        install_claude(cmd_str, options, env, &mut report).await?;
    }
    if matches!(options.clients, Clients::Codex | Clients::All) {
        install_codex(cmd_str, options, env, &mut report)?;
    }
    if matches!(options.clients, Clients::Pi | Clients::All) {
        install_pi(cmd_str, options, env, &mut report)?;
    }
    if matches!(options.clients, Clients::Antigravity | Clients::All) {
        install_antigravity(cmd_str, options, env, &mut report)?;
    }
    Ok(report)
}

async fn install_claude(
    command: &str,
    options: &InstallOptions,
    env: &InstallEnv,
    report: &mut InstallReport,
) -> anyhow::Result<()> {
    let args = serve_args_for("claude");
    let config_path = env
        .claude_config_dir
        .as_ref()
        .unwrap_or(&env.home)
        .join(".claude.json");

    let doc = read_json_or_empty(&config_path)?;
    if json_server_matches(&doc, command, &args) {
        report.notes.push(format!(
            "Claude Code: {SERVER_NAME} is already registered as `{command} mcp --client claude`"
        ));
        return Ok(());
    }

    if let Some(claude_bin) = env.find_program("claude") {
        report.changes.push(format!(
            "Claude Code: {} {SERVER_NAME} as `{command} mcp --client claude`",
            if options.dry_run {
                "would register"
            } else {
                "registered"
            }
        ));
        if options.dry_run {
            return Ok(());
        }
        if doc
            .get("mcpServers")
            .and_then(|s| s.get(SERVER_NAME))
            .is_some()
        {
            let _ = run_claude_cli(
                &claude_bin,
                env,
                ["mcp", "remove", "--scope", "user", SERVER_NAME],
            )
            .await;
        }
        return run_claude_cli(
            &claude_bin,
            env,
            [
                "mcp",
                "add",
                "--scope",
                "user",
                SERVER_NAME,
                "--",
                command,
                "mcp",
                "--client",
                "claude",
            ],
        )
        .await;
    }

    if options.clients == Clients::All && !config_path.exists() {
        report.notes.push(
            "Claude Code: skipped (`claude` is not on PATH and ~/.claude.json is absent)".into(),
        );
        return Ok(());
    }

    report.changes.push(format!(
        "Claude Code: {} {SERVER_NAME} in {}",
        if options.dry_run {
            "would update"
        } else {
            "updated"
        },
        config_path.display()
    ));
    if !options.dry_run {
        let mut updated = doc;
        upsert_json_mcp_server(&mut updated, command, &args)?;
        atomic_write_json(&config_path, &updated)?;
    }
    Ok(())
}

async fn run_claude_cli<'a>(
    claude: &Path,
    env: &InstallEnv,
    args: impl IntoIterator<Item = &'a str>,
) -> anyhow::Result<()> {
    let mut cmd = Command::new(claude);
    cmd.args(args)
        .env("HOME", &env.home)
        .current_dir(&env.home)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(dir) = &env.claude_config_dir {
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    let out = cmd
        .output()
        .await
        .with_context(|| format!("cannot run {}", claude.display()))?;
    if !out.status.success() {
        bail!(
            "`claude` failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn install_codex(
    command: &str,
    options: &InstallOptions,
    env: &InstallEnv,
    report: &mut InstallReport,
) -> anyhow::Result<()> {
    let codex_dir = env
        .codex_home
        .clone()
        .unwrap_or_else(|| env.home.join(".codex"));
    if options.clients == Clients::All && !codex_dir.exists() && env.find_program("codex").is_none()
    {
        report.notes.push(format!(
            "Codex: skipped (`codex` is not on PATH and {} does not exist)",
            codex_dir.display()
        ));
        return Ok(());
    }

    let path = codex_dir.join("config.toml");
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut doc: DocumentMut = raw
        .parse()
        .with_context(|| format!("{} is not valid TOML", path.display()))?;

    if !upsert_codex_toml(&mut doc, command)? {
        report.notes.push(format!(
            "Codex: {SERVER_NAME} is already registered in {}",
            path.display()
        ));
        return Ok(());
    }

    report.changes.push(format!(
        "Codex: {} {SERVER_NAME} in {}",
        if options.dry_run {
            "would update"
        } else {
            "updated"
        },
        path.display()
    ));
    if !options.dry_run {
        atomic_write_bytes(&path, doc.to_string().as_bytes())?;
    }
    Ok(())
}

fn upsert_codex_toml(doc: &mut DocumentMut, command: &str) -> anyhow::Result<bool> {
    let expected_args = serve_args_for("codex");
    let servers = doc
        .entry("mcp_servers")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .context("`mcp_servers` in Codex config.toml is not a table")?;

    let entry = servers
        .entry(SERVER_NAME)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .with_context(|| format!("`mcp_servers.{SERVER_NAME}` is not a table"))?;

    let cur_cmd = entry.get("command").and_then(Item::as_str);
    let cur_args: Option<Vec<&str>> = entry
        .get("args")
        .and_then(Item::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect());
    let cur_start = entry.get("startup_timeout_sec").and_then(Item::as_integer);
    let cur_tool = entry.get("tool_timeout_sec").and_then(Item::as_integer);

    if cur_cmd == Some(command)
        && cur_args.as_deref() == Some(&expected_args)
        && cur_start == Some(CODEX_STARTUP_TIMEOUT_SEC)
        && cur_tool == Some(CODEX_TOOL_TIMEOUT_SEC)
    {
        return Ok(false);
    }

    let mut arr = Array::new();
    for a in expected_args {
        arr.push(a);
    }
    entry.insert("command", toml_edit::value(command));
    entry.insert("args", toml_edit::value(arr));
    entry.insert(
        "startup_timeout_sec",
        toml_edit::value(CODEX_STARTUP_TIMEOUT_SEC),
    );
    entry.insert("tool_timeout_sec", toml_edit::value(CODEX_TOOL_TIMEOUT_SEC));
    Ok(true)
}

fn install_pi(
    command: &str,
    options: &InstallOptions,
    env: &InstallEnv,
    report: &mut InstallReport,
) -> anyhow::Result<()> {
    let pi_dir = env
        .pi_agent_dir
        .clone()
        .unwrap_or_else(|| env.home.join(".pi").join("agent"));
    if options.clients == Clients::All
        && env.pi_agent_dir.is_none()
        && !env.home.join(".pi").exists()
        && env.find_program("pi").is_none()
    {
        report
            .notes
            .push("Pi: skipped (`~/.pi` does not exist and `pi` is not on PATH)".into());
        return Ok(());
    }

    let args = serve_args_for("pi");
    let path = pi_dir.join("mcp.json");
    let mut doc = read_json_or_empty(&path)?;
    if pi_server_matches(&doc, command, &args) {
        report.notes.push(format!(
            "Pi: {SERVER_NAME} is already registered in {}",
            path.display()
        ));
        return Ok(());
    }

    report.changes.push(format!(
        "Pi: {} {SERVER_NAME} in {}",
        if options.dry_run {
            "would update"
        } else {
            "updated"
        },
        path.display()
    ));
    if !options.dry_run {
        upsert_pi_mcp_server(&mut doc, command, &args)?;
        atomic_write_json(&path, &doc)?;
    }
    Ok(())
}

fn pi_server_matches(doc: &serde_json::Value, command: &str, expected_args: &[&str]) -> bool {
    if !json_server_matches(doc, command, expected_args) {
        return false;
    }
    let Some(srv) = doc.get("mcpServers").and_then(|s| s.get(SERVER_NAME)) else {
        return false;
    };
    srv.get("exposure").and_then(|v| v.as_str()) == Some(PI_EXPOSURE_MODE)
        && srv.get("timeout").and_then(|v| v.as_u64()) == Some(PI_TOOL_TIMEOUT_SEC)
        && srv.get("description").and_then(|v| v.as_str()) == Some(PI_SERVER_DESCRIPTION)
}

fn upsert_pi_mcp_server(
    doc: &mut serde_json::Value,
    command: &str,
    args: &[&str],
) -> anyhow::Result<()> {
    let root = doc
        .as_object_mut()
        .context("root of Pi mcp.json configuration must be an object")?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("`mcpServers` must be a JSON object")?;
    servers.insert(
        SERVER_NAME.to_owned(),
        serde_json::json!({
            "command": command,
            "args": args,
            "exposure": PI_EXPOSURE_MODE,
            "timeout": PI_TOOL_TIMEOUT_SEC,
            "description": PI_SERVER_DESCRIPTION,
        }),
    );
    Ok(())
}

fn install_antigravity(
    command: &str,
    options: &InstallOptions,
    env: &InstallEnv,
    report: &mut InstallReport,
) -> anyhow::Result<()> {
    let cfg_dir = env
        .gemini_config_dir
        .clone()
        .unwrap_or_else(|| env.home.join(".gemini").join("config"));
    if options.clients == Clients::All
        && !env.home.join(".gemini").exists()
        && env.find_program("agy").is_none()
    {
        report.notes.push(
            "Antigravity: skipped (`~/.gemini` does not exist and `agy` is not on PATH)".into(),
        );
        return Ok(());
    }

    let args = serve_args_for("antigravity");
    let path = cfg_dir.join("mcp_config.json");
    let mut doc = read_json_or_empty(&path)?;
    if json_server_matches(&doc, command, &args) {
        report.notes.push(format!(
            "Antigravity: {SERVER_NAME} is already registered in {}",
            path.display()
        ));
        return Ok(());
    }

    report.changes.push(format!(
        "Antigravity: {} {SERVER_NAME} in {}",
        if options.dry_run {
            "would update"
        } else {
            "updated"
        },
        path.display()
    ));
    if !options.dry_run {
        upsert_json_mcp_server(&mut doc, command, &args)?;
        atomic_write_json(&path, &doc)?;
    }
    Ok(())
}

fn read_json_or_empty(path: &Path) -> anyhow::Result<serde_json::Value> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(serde_json::json!({})),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(&raw).with_context(|| format!("{} is not valid JSON", path.display()))
}

fn json_server_matches(doc: &serde_json::Value, command: &str, expected_args: &[&str]) -> bool {
    let Some(srv) = doc.get("mcpServers").and_then(|s| s.get(SERVER_NAME)) else {
        return false;
    };
    let cmd_ok = srv.get("command").and_then(|v| v.as_str()) == Some(command);
    let args_ok = srv
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
        .as_deref()
        == Some(expected_args);
    cmd_ok && args_ok
}

fn upsert_json_mcp_server(
    doc: &mut serde_json::Value,
    command: &str,
    args: &[&str],
) -> anyhow::Result<()> {
    let root = doc
        .as_object_mut()
        .context("root of MCP JSON configuration must be an object")?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("`mcpServers` must be a JSON object")?;
    servers.insert(
        SERVER_NAME.to_owned(),
        serde_json::json!({
            "command": command,
            "args": args,
        }),
    );
    Ok(())
}

fn atomic_write_json(path: &Path, value: &serde_json::Value) -> anyhow::Result<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    atomic_write_bytes(path, text.as_bytes())
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .context("config path has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("cannot create directory {}", parent.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("cannot create temp file in {}", parent.display()))?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot persist {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn installs_into_claude_codex_pi_and_empty_antigravity_configs() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().to_path_buf();
        fs::create_dir_all(home.join(".codex"))?;
        fs::create_dir_all(home.join(".pi/agent"))?;
        fs::create_dir_all(home.join(".gemini/config"))?;
        fs::write(home.join(".gemini/config/mcp_config.json"), "")?;
        fs::write(home.join(".claude.json"), "{}")?;

        let env = InstallEnv {
            home: home.clone(),
            claude_config_dir: None,
            codex_home: None,
            pi_agent_dir: None,
            gemini_config_dir: None,
            path: None,
        };
        let opts = InstallOptions {
            command: PathBuf::from("/run/current-system/sw/bin/sketchctl"),
            clients: Clients::All,
            dry_run: false,
        };

        let r1 = install_with_env(&opts, &env).await?;
        assert_eq!(r1.changes.len(), 4);

        let r2 = install_with_env(&opts, &env).await?;
        assert!(r2.changes.is_empty());
        assert_eq!(r2.notes.len(), 4);

        let agy: serde_json::Value = serde_json::from_str(&fs::read_to_string(
            home.join(".gemini/config/mcp_config.json"),
        )?)?;
        assert_eq!(
            agy["mcpServers"]["sketch-control-panel"]["command"],
            "/run/current-system/sw/bin/sketchctl"
        );
        assert_eq!(
            agy["mcpServers"]["sketch-control-panel"]["args"],
            serde_json::json!(["mcp", "--client", "antigravity"])
        );

        let pi: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(home.join(".pi/agent/mcp.json"))?)?;
        assert_eq!(
            pi["mcpServers"]["sketch-control-panel"]["args"],
            serde_json::json!(["mcp", "--client", "pi"])
        );
        assert_eq!(
            pi["mcpServers"]["sketch-control-panel"]["exposure"],
            "deferred"
        );
        assert_eq!(pi["mcpServers"]["sketch-control-panel"]["timeout"], 300);
        Ok(())
    }
}
