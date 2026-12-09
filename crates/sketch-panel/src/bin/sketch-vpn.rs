//! `sketch-vpn`: the privileged steps behind the control panel's VPN sheet.
//!
//! `sketch-vpn status` runs as a socket-activated service with only
//! `CAP_NET_ADMIN`. For each connection on its socket it writes the live
//! WireGuard peer state (endpoint, last handshake, transfer counters) from
//! `wg show all dump`, without the private and preshared keys, and it stops
//! after a minute without connections.
//!
//! `sketch-vpn rebuild` runs under `pkexec` and switches the system to the
//! configuration flake and host named in `/etc/sketch/vpn.json`, which the
//! NixOS module writes. It takes no other arguments.

use std::os::fd::FromRawFd;
use std::process::ExitCode;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

const VPN_JSON: &str = "/etc/sketch/vpn.json";
const IDLE: Duration = Duration::from_secs(60);

/// Peer lines of `wg show all dump` as `interface public-key endpoint
/// allowed-ips handshake rx tx keepalive`, without the preshared key.
/// Interface lines, which carry the private key, are dropped.
fn sanitize(dump: &str) -> String {
    let mut out = String::new();
    for line in dump.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        // Peer: iface, public, preshared, endpoint, allowed, handshake, rx, tx, keepalive.
        if let [
            iface,
            public,
            _psk,
            endpoint,
            allowed,
            hs,
            rx,
            tx,
            keepalive,
        ] = f.as_slice()
        {
            out.push_str(&[*iface, public, endpoint, allowed, hs, rx, tx, keepalive].join("\t"));
            out.push('\n');
        }
    }
    out
}

async fn dump() -> String {
    match tokio::process::Command::new("wg")
        .args(["show", "all", "dump"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => sanitize(&String::from_utf8_lossy(&o.stdout)),
        Ok(o) => {
            eprintln!("wg: {}", String::from_utf8_lossy(&o.stderr).trim());
            String::new()
        }
        Err(e) => {
            eprintln!("wg: {e}");
            String::new()
        }
    }
}

async fn status() -> Result<(), String> {
    let pid_ok = std::env::var("LISTEN_PID")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        == Some(std::process::id());
    let fds = std::env::var("LISTEN_FDS")
        .ok()
        .and_then(|n| n.parse::<i32>().ok());
    if !pid_ok || fds != Some(1) {
        return Err("status runs from its systemd socket only".into());
    }
    // SAFETY: systemd passes exactly one listening socket as fd 3 (checked
    // above), and nothing else in this process owns it.
    let std_listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(3) };
    std_listener
        .set_nonblocking(true)
        .map_err(|e| e.to_string())?;
    let listener = tokio::net::UnixListener::from_std(std_listener).map_err(|e| e.to_string())?;
    while let Ok(conn) = tokio::time::timeout(IDLE, listener.accept()).await {
        let Ok((mut stream, _)) = conn else { continue };
        let text = dump().await;
        let _ =
            tokio::time::timeout(Duration::from_secs(2), stream.write_all(text.as_bytes())).await;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct HostConfig {
    flake: String,
    host: String,
}

fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 63
        && !h.starts_with('-')
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn rebuild() -> Result<(), String> {
    if std::env::var_os("PKEXEC_UID").is_none() {
        return Err("rebuild runs through pkexec only".into());
    }
    let text = std::fs::read_to_string(VPN_JSON).map_err(|e| format!("{VPN_JSON}: {e}"))?;
    let c: HostConfig = serde_json::from_str(&text).map_err(|e| format!("{VPN_JSON}: {e}"))?;
    if !valid_host(&c.host) {
        return Err(format!("{VPN_JSON}: host is not a host name"));
    }
    let flake = std::fs::canonicalize(&c.flake).map_err(|e| format!("{}: {e}", c.flake))?;
    if !flake.join("flake.nix").is_file() {
        return Err(format!("{} has no flake.nix", flake.display()));
    }
    let flake = flake
        .to_str()
        .filter(|f| !f.contains(['#', '?']))
        .ok_or("the flake path has characters a flake reference cannot hold")?;
    let out = std::process::Command::new("/run/current-system/sw/bin/nixos-rebuild")
        .env_clear()
        .env("PATH", "/run/current-system/sw/bin")
        .env("HOME", "/root")
        .args(["switch", "--flake"])
        .arg(format!("{flake}#{}", c.host))
        .output()
        .map_err(|e| format!("nixos-rebuild: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with("error:"))
        .or_else(|| err.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("nixos-rebuild failed");
    Err(line.trim().to_owned())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [cmd] if cmd == "status" => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
            .and_then(|rt| rt.block_on(status())),
        [cmd] if cmd == "rebuild" => rebuild(),
        _ => {
            eprintln!("usage: sketch-vpn status|rebuild");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_removed_from_the_dump() {
        let dump = "wg-home\tPRIVATE=\tPUBLIC=\t51820\toff\n\
                    wg-home\tPEER=\tPSK=\t198.51.100.7:51820\t0.0.0.0/0\t1765000000\t10\t20\t25\n";
        let out = sanitize(dump);
        assert_eq!(
            out,
            "wg-home\tPEER=\t198.51.100.7:51820\t0.0.0.0/0\t1765000000\t10\t20\t25\n"
        );
        assert!(!out.contains("PRIVATE") && !out.contains("PSK"));
    }

    #[test]
    fn host_names_are_checked() {
        assert!(valid_host("my-laptop"));
        assert!(!valid_host("../etc"));
        assert!(!valid_host("a#b"));
        assert!(!valid_host("-x"));
    }
}
