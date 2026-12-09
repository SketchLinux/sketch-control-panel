//! VPN: WireGuard profiles from NetworkManager over D-Bus, live peer state
//! (handshake, transfer) from the `sketch-vpn status` socket, and the kill
//! switch, which is the NixOS option `sketch.vpn.killSwitch` in the user's
//! `hosts/<host>/panel.nix`.
//!
//! Profile changes are NetworkManager calls, so NetworkManager asks polkit.
//! The private key goes to NetworkManager once, on import, and is never read back.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::wgconf::{Cidr, Conf, Secret};
use super::{hostnix, proxy, read, short_err};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// Socket of the `sketch-vpn status` service (see `nix/module.nix`).
const STATUS_SOCKET: &str = "/run/sketch-control-panel/wireguard.sock";
/// Written by the NixOS module: the configuration flake, host name, and the
/// kill switch of the running system.
const VPN_JSON: &str = "/etc/sketch/vpn.json";
pub const KILL_SWITCH: &str = "sketch.vpn.killSwitch";

#[derive(Debug, Clone, Default)]
pub struct PeerInfo {
    pub public_key: String,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
}

/// Live state of one peer, from the kernel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeerLive {
    pub interface: String,
    pub public_key: String,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    /// Seconds since the epoch; 0 = no handshake yet.
    pub handshake: u64,
    pub rx: u64,
    pub tx: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Tunnel {
    pub id: String,
    pub uuid: String,
    pub path: String,
    pub interface: String,
    pub autoconnect: bool,
    pub peers: Vec<PeerInfo>,
    pub addresses: Vec<String>,
    pub dns: Vec<String>,
    /// NetworkManager `Connection.Active` path while the tunnel is up or coming up.
    pub active: Option<String>,
    /// 1 activating, 2 activated, 3 deactivating (NMActiveConnectionState).
    pub state: u32,
    pub live: Vec<PeerLive>,
}

impl Tunnel {
    pub fn connected(&self) -> bool {
        self.state == 2
    }

    /// Whether a peer takes the IPv4 default route; `None` while the allowed
    /// IPs are not known.
    pub fn carries_all(&self) -> Option<bool> {
        let mut ips = self.peers.iter().flat_map(|p| &p.allowed_ips).peekable();
        ips.peek()?;
        Some(ips.any(|a| a == "0.0.0.0/0"))
    }

    /// Fills in what NetworkManager did not give an unprivileged reader (it may
    /// return only the public key of each peer) from the kernel's peer state.
    fn complete_from_live(&mut self) {
        for l in &self.live {
            if l.public_key.is_empty() {
                continue;
            }
            let p = match self.peers.iter_mut().find(|p| p.public_key == l.public_key) {
                Some(p) => p,
                None => {
                    self.peers.push(PeerInfo {
                        public_key: l.public_key.clone(),
                        ..Default::default()
                    });
                    let n = self.peers.len() - 1;
                    &mut self.peers[n]
                }
            };
            if p.endpoint.is_empty() {
                p.endpoint = l.endpoint.clone();
            }
            if p.allowed_ips.is_empty() {
                p.allowed_ips = l.allowed_ips.clone();
            }
        }
    }
}

/// Where the kill switch is set, and what it is.
#[derive(Debug, Clone, Default)]
pub struct KillSwitch {
    /// `hosts/<host>/panel.nix` in the configuration repository.
    pub file: Option<PathBuf>,
    /// The value in that file; `None` when the file does not set it.
    pub configured: Option<bool>,
    /// The value of the running system; `None` when the system has no such option.
    pub running: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Vpn {
    pub tunnels: Vec<Tunnel>,
    pub kill: KillSwitch,
    /// The status service answered, so handshakes and counters are known.
    pub live: bool,
    pub error: Option<String>,
}

type Settings = HashMap<String, HashMap<String, OwnedValue>>;

fn get<'a>(s: &'a Settings, section: &str, key: &str) -> Option<&'a Value<'static>> {
    s.get(section)?.get(key).map(|v| &**v)
}

fn get_str(s: &Settings, section: &str, key: &str) -> Option<String> {
    match get(s, section, key)? {
        Value::Str(v) => Some(v.to_string()),
        _ => None,
    }
}

fn get_bool(s: &Settings, section: &str, key: &str) -> Option<bool> {
    match get(s, section, key)? {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn array(v: Option<&Value<'_>>) -> Vec<Value<'static>> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.try_to_owned().ok())
            .map(Into::into)
            .collect(),
        _ => Vec::new(),
    }
}

fn dict_str(d: &Value<'_>, key: &str) -> Option<String> {
    let Value::Dict(d) = d else { return None };
    match d.get::<&str, Value<'_>>(&key).ok().flatten()? {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn dict_u32(d: &Value<'_>, key: &str) -> Option<u32> {
    let Value::Dict(d) = d else { return None };
    match d.get::<&str, Value<'_>>(&key).ok().flatten()? {
        Value::U32(n) => Some(n),
        _ => None,
    }
}

fn strings(v: &Value<'_>) -> Vec<String> {
    array(Some(v))
        .into_iter()
        .filter_map(|x| match x {
            Value::Str(s) => Some(s.to_string()),
            _ => None,
        })
        .collect()
}

fn tunnel_from(path: String, s: &Settings) -> Option<Tunnel> {
    if get_str(s, "connection", "type").as_deref() != Some("wireguard") {
        return None;
    }
    let peers = array(get(s, "wireguard", "peers"))
        .iter()
        .map(|p| PeerInfo {
            public_key: dict_str(p, "public-key").unwrap_or_default(),
            endpoint: dict_str(p, "endpoint").unwrap_or_default(),
            allowed_ips: match p {
                Value::Dict(d) => d
                    .get::<&str, Value<'_>>(&"allowed-ips")
                    .ok()
                    .flatten()
                    .map(|v| strings(&v))
                    .unwrap_or_default(),
                _ => Vec::new(),
            },
        })
        .collect();
    let mut addresses = Vec::new();
    let mut dns = Vec::new();
    for fam in ["ipv4", "ipv6"] {
        for a in array(get(s, fam, "address-data")) {
            if let (Some(ip), Some(p)) = (dict_str(&a, "address"), dict_u32(&a, "prefix")) {
                addresses.push(format!("{ip}/{p}"));
            }
        }
        let data = get(s, fam, "dns-data").map(strings).unwrap_or_default();
        if !data.is_empty() {
            dns.extend(data);
            continue;
        }
        for d in array(get(s, fam, "dns")) {
            match d {
                Value::U32(n) => dns.push(Ipv4Addr::from(n.to_ne_bytes()).to_string()),
                Value::Array(bytes) => {
                    let b: Vec<u8> = bytes
                        .iter()
                        .filter_map(|x| match x {
                            Value::U8(b) => Some(*b),
                            _ => None,
                        })
                        .collect();
                    if let Ok(b) = <[u8; 16]>::try_from(b.as_slice()) {
                        dns.push(Ipv6Addr::from(b).to_string());
                    }
                }
                _ => {}
            }
        }
    }
    Some(Tunnel {
        id: get_str(s, "connection", "id").unwrap_or_default(),
        uuid: get_str(s, "connection", "uuid").unwrap_or_default(),
        interface: get_str(s, "connection", "interface-name").unwrap_or_default(),
        autoconnect: get_bool(s, "connection", "autoconnect").unwrap_or(true),
        path,
        peers,
        addresses,
        dns,
        ..Default::default()
    })
}

async fn tunnels() -> Result<Vec<Tunnel>, String> {
    let settings = proxy(NM, SETTINGS_PATH, SETTINGS).await?;
    let paths: Vec<OwnedObjectPath> = settings
        .call("ListConnections", &())
        .await
        .map_err(short_err)?;
    let mut out = Vec::new();
    for p in paths {
        let Ok(c) = proxy(NM, p.as_str(), CONNECTION).await else {
            continue;
        };
        let Ok(s) = c.call::<_, _, Settings>("GetSettings", &()).await else {
            continue;
        };
        if let Some(t) = tunnel_from(p.to_string(), &s) {
            out.push(t);
        }
    }
    let nm = proxy(NM, NM_PATH, NM).await?;
    let active: Vec<OwnedObjectPath> = nm
        .get_property("ActiveConnections")
        .await
        .unwrap_or_default();
    for a in active {
        let Ok(ac) = proxy(NM, a.as_str(), ACTIVE).await else {
            continue;
        };
        let uuid: String = ac.get_property("Uuid").await.unwrap_or_default();
        if let Some(t) = out.iter_mut().find(|t| t.uuid == uuid) {
            t.state = ac.get_property("State").await.unwrap_or(0);
            t.active = Some(a.to_string());
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Parses the lines of `sketch-vpn status`:
/// `interface public-key endpoint allowed-ips handshake rx tx`, tab separated.
pub fn parse_status(text: &str) -> Vec<PeerLive> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let [iface, key, endpoint, allowed, hs, rx, tx, ..] = f.as_slice() else {
                return None;
            };
            Some(PeerLive {
                interface: (*iface).to_owned(),
                public_key: (*key).to_owned(),
                endpoint: if *endpoint == "(none)" {
                    String::new()
                } else {
                    (*endpoint).to_owned()
                },
                allowed_ips: allowed
                    .split(',')
                    .filter(|a| !a.is_empty() && *a != "(none)")
                    .map(str::to_owned)
                    .collect(),
                handshake: hs.parse().ok()?,
                rx: rx.parse().ok()?,
                tx: tx.parse().ok()?,
            })
        })
        .collect()
}

async fn live() -> Option<Vec<PeerLive>> {
    let path = std::env::var("SKETCH_VPN_STATUS_SOCKET").unwrap_or_else(|_| STATUS_SOCKET.into());
    let fut = async {
        let mut s = tokio::net::UnixStream::connect(&path).await.ok()?;
        let mut text = String::new();
        s.read_to_string(&mut text).await.ok()?;
        Some(parse_status(&text))
    };
    tokio::time::timeout(Duration::from_secs(2), fut)
        .await
        .ok()
        .flatten()
}

/// Counters from sysfs, for when the status service is not running.
fn sysfs_counters(iface: &str) -> Option<(u64, u64)> {
    if iface.is_empty() || iface.contains('/') {
        return None;
    }
    let dir = Path::new("/sys/class/net").join(iface).join("statistics");
    Some((
        super::read_u64(dir.join("rx_bytes"))?,
        super::read_u64(dir.join("tx_bytes"))?,
    ))
}

/// Configuration repository and host, as the NixOS module describes them.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostConfig {
    pub flake: String,
    pub host: String,
    pub kill_switch: Option<bool>,
}

fn host_config() -> HostConfig {
    let path = std::env::var("SKETCH_VPN_JSON").unwrap_or_else(|_| VPN_JSON.into());
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(c) = serde_json::from_str::<HostConfig>(&text)
    {
        return c;
    }
    let flake = std::env::var("SKETCH_FLAKE_LOCK")
        .ok()
        .and_then(|l| {
            Path::new(&l)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "/etc/nixos".into());
    HostConfig {
        flake,
        host: read("/proc/sys/kernel/hostname").unwrap_or_default(),
        kill_switch: None,
    }
}

/// `hosts/<host>/panel.nix` under the flake, after checking that the host exists.
fn panel_nix(c: &HostConfig) -> Result<PathBuf, String> {
    if c.host.is_empty() || c.host.contains('/') || c.host.starts_with('.') {
        return Err("the host name is not known".into());
    }
    // `/etc/nixos` is often a link to the repository; resolve it so git sees the real path.
    let flake =
        std::fs::canonicalize(&c.flake).map_err(|e| format!("{}: {}", c.flake, short_err(e)))?;
    let dir = flake.join("hosts").join(&c.host);
    if !dir.join("default.nix").exists() {
        return Err(format!(
            "{} has no hosts/{}/default.nix",
            flake.display(),
            c.host
        ));
    }
    Ok(dir.join("panel.nix"))
}

fn kill_switch() -> KillSwitch {
    let c = host_config();
    let mut k = KillSwitch {
        running: c.kill_switch,
        ..Default::default()
    };
    match panel_nix(&c) {
        Ok(file) => {
            k.configured = std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| hostnix::get_bool(&t, KILL_SWITCH));
            k.file = Some(file);
        }
        Err(e) => k.error = Some(e),
    }
    k
}

pub async fn read_state() -> Vpn {
    let mut v = Vpn {
        kill: tokio::task::spawn_blocking(kill_switch)
            .await
            .unwrap_or_default(),
        ..Default::default()
    };
    match tunnels().await {
        Ok(t) => v.tunnels = t,
        Err(e) => v.error = Some(e),
    }
    let peers = live().await;
    v.live = peers.is_some();
    let peers = peers.unwrap_or_default();
    for t in &mut v.tunnels {
        if !t.connected() || t.interface.is_empty() {
            continue;
        }
        t.live = peers
            .iter()
            .filter(|p| p.interface == t.interface)
            .cloned()
            .collect();
        if t.live.is_empty()
            && let Some((rx, tx)) = sysfs_counters(&t.interface)
        {
            t.live.push(PeerLive {
                interface: t.interface.clone(),
                rx,
                tx,
                ..Default::default()
            });
        }
        t.complete_from_live();
    }
    v
}

/// A config waiting to be saved: its name, and the parse result.
#[derive(Debug, Clone)]
pub struct Import {
    pub name: String,
    pub conf: Result<Conf, Vec<String>>,
}

impl Import {
    pub fn new(name: &str, text: &Secret) -> Self {
        Self {
            name: profile_name(name),
            conf: super::wgconf::parse(text.expose()),
        }
    }
}

/// A profile name from a file name: `home-router.conf` → `home-router`.
pub fn profile_name(file: &str) -> String {
    let stem = file.rsplit('/').next().unwrap_or(file);
    let stem = stem.strip_suffix(".conf").unwrap_or(stem);
    let name: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(32)
        .collect();
    if name.is_empty() {
        "wireguard".into()
    } else {
        name
    }
}

/// A free interface name of at most 15 characters, such as `wg-home-router`.
pub fn interface_name(name: &str, taken: &[String]) -> String {
    let base: String = format!("wg-{}", name.to_ascii_lowercase())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(15)
        .collect();
    if !taken.contains(&base) {
        return base;
    }
    (1..100)
        .map(|n| {
            let suffix = format!("-{n}");
            format!("{}{suffix}", &base[..base.len().min(15 - suffix.len())])
        })
        .find(|c| !taken.contains(c))
        .unwrap_or(base)
}

type Section<'a> = HashMap<&'static str, Value<'a>>;

fn addr_data(addrs: &[&Cidr]) -> Value<'static> {
    let v: Vec<HashMap<&str, Value<'static>>> = addrs
        .iter()
        .map(|c| {
            HashMap::from([
                ("address", Value::from(c.addr.to_string())),
                ("prefix", Value::from(u32::from(c.prefix))),
            ])
        })
        .collect();
    Value::from(v)
}

/// NetworkManager settings for a parsed config.
fn nm_settings(
    name: &str,
    iface: &str,
    c: &Conf,
    autoconnect: bool,
) -> HashMap<&'static str, Section<'static>> {
    let ifc = &c.interface;
    let all = c.carries_all();
    let mut wg: Section<'static> = HashMap::from([
        (
            "private-key",
            Value::from(ifc.private_key.expose().to_owned()),
        ),
        ("private-key-flags", Value::from(0u32)),
    ]);
    if let Some(p) = ifc.listen_port {
        wg.insert("listen-port", Value::from(u32::from(p)));
    }
    if let Some(m) = ifc.mtu {
        wg.insert("mtu", Value::from(m));
    }
    if let Some(f) = ifc.fwmark {
        wg.insert("fwmark", Value::from(f));
    }
    let peers: Vec<HashMap<&str, Value<'static>>> = c
        .peers
        .iter()
        .map(|p| {
            let mut m = HashMap::from([
                ("public-key", Value::from(p.public_key.clone())),
                ("endpoint", Value::from(p.endpoint.clone())),
                (
                    "allowed-ips",
                    Value::from(
                        p.allowed_ips
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>(),
                    ),
                ),
            ]);
            if let Some(k) = p.keepalive {
                m.insert("persistent-keepalive", Value::from(u32::from(k)));
            }
            if let Some(psk) = &p.preshared_key {
                m.insert("preshared-key", Value::from(psk.expose().to_owned()));
                m.insert("preshared-key-flags", Value::from(0u32));
            }
            m
        })
        .collect();
    wg.insert("peers", Value::from(peers));

    let mut sections = HashMap::from([
        (
            "connection",
            HashMap::from([
                ("id", Value::from(name.to_owned())),
                ("uuid", Value::from(uuid::Uuid::new_v4().to_string())),
                ("type", Value::from("wireguard")),
                ("interface-name", Value::from(iface.to_owned())),
                ("autoconnect", Value::from(autoconnect)),
            ]),
        ),
        ("wireguard", wg),
    ]);
    for v6 in [false, true] {
        let addrs: Vec<&Cidr> = ifc
            .addresses
            .iter()
            .filter(|a| a.addr.is_ipv6() == v6)
            .collect();
        let dns: Vec<IpAddr> = ifc
            .dns
            .iter()
            .copied()
            .filter(|d| d.is_ipv6() == v6)
            .collect();
        let mut s: Section<'static> = HashMap::new();
        if addrs.is_empty() {
            s.insert("method", Value::from("disabled"));
        } else {
            s.insert("method", Value::from("manual"));
            s.insert("address-data", addr_data(&addrs));
        }
        if !dns.is_empty() {
            if v6 {
                let d: Vec<Vec<u8>> = dns
                    .iter()
                    .filter_map(|d| match d {
                        IpAddr::V6(a) => Some(a.octets().to_vec()),
                        IpAddr::V4(_) => None,
                    })
                    .collect();
                s.insert("dns", Value::from(d));
            } else {
                let d: Vec<u32> = dns
                    .iter()
                    .filter_map(|d| match d {
                        IpAddr::V4(a) => Some(u32::from_ne_bytes(a.octets())),
                        IpAddr::V6(_) => None,
                    })
                    .collect();
                s.insert("dns", Value::from(d));
            }
        }
        if !addrs.is_empty() {
            // With all traffic in the tunnel, send every DNS query through it too.
            let mut search = ifc.dns_search.clone();
            if all && !dns.is_empty() {
                search.push("~".into());
                s.insert("dns-priority", Value::from(-50i32));
            }
            if !search.is_empty() {
                s.insert("dns-search", Value::from(search));
            }
        }
        sections.insert(if v6 { "ipv6" } else { "ipv4" }, s);
    }
    sections
}

/// Saves a parsed config as a NetworkManager profile that connects at startup.
pub async fn add(import: Import, taken: Vec<String>) -> Result<(), String> {
    let conf = import
        .conf
        .map_err(|_| "the config has errors".to_owned())?;
    let iface = interface_name(&import.name, &taken);
    let settings = proxy(NM, SETTINGS_PATH, SETTINGS).await?;
    let s = nm_settings(&import.name, &iface, &conf, true);
    settings
        .call::<_, _, OwnedObjectPath>("AddConnection", &(s,))
        .await
        .map(|_| ())
        .map_err(short_err)
}

pub async fn connect(path: String) -> Result<(), String> {
    let nm = proxy(NM, NM_PATH, NM).await?;
    let conn = zbus::zvariant::ObjectPath::try_from(path.as_str()).map_err(short_err)?;
    let root = zbus::zvariant::ObjectPath::from_static_str_unchecked("/");
    nm.call::<_, _, OwnedObjectPath>("ActivateConnection", &(conn, root.clone(), root))
        .await
        .map(|_| ())
        .map_err(short_err)
}

pub async fn disconnect(active: String) -> Result<(), String> {
    let nm = proxy(NM, NM_PATH, NM).await?;
    let a = zbus::zvariant::ObjectPath::try_from(active.as_str()).map_err(short_err)?;
    nm.call::<_, _, ()>("DeactivateConnection", &(a,))
        .await
        .map_err(short_err)
}

/// Sets `connection.autoconnect`. The update has no secrets, so NetworkManager keeps the stored ones.
pub async fn set_autoconnect(path: String, on: bool) -> Result<(), String> {
    let c = proxy(NM, &path, CONNECTION).await?;
    let mut s: Settings = c.call("GetSettings", &()).await.map_err(short_err)?;
    let conn = s.entry("connection".into()).or_default();
    conn.insert("autoconnect".into(), OwnedValue::from(on));
    c.call::<_, _, ()>("Update", &(s,)).await.map_err(short_err)
}

pub async fn remove(path: String) -> Result<(), String> {
    let c = proxy(NM, &path, CONNECTION).await?;
    c.call::<_, _, ()>("Delete", &()).await.map_err(short_err)
}

/// Writes the kill switch into `hosts/<host>/panel.nix`. The running system
/// changes only after a rebuild.
pub async fn write_kill_switch(on: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let file = panel_nix(&host_config())?;
        let existed = file.exists();
        let old = if existed {
            std::fs::read_to_string(&file)
                .map_err(|e| format!("{}: {}", file.display(), short_err(e)))?
        } else {
            String::new()
        };
        let new =
            hostnix::set_bool(&old, KILL_SWITCH, on).map_err(|e| format!("panel.nix: {e}"))?;
        let tmp = file.with_extension("nix.tmp");
        std::fs::write(&tmp, new)
            .and_then(|()| {
                if let Ok(m) = std::fs::metadata(&file) {
                    std::fs::set_permissions(&tmp, m.permissions())?;
                }
                std::fs::rename(&tmp, &file)
            })
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("{}: {}", file.display(), short_err(e))
            })?;
        if !existed {
            track_in_git(&file);
        }
        Ok(())
    })
    .await
    .map_err(short_err)?
}

/// A flake in git sees only tracked files, so a new `panel.nix` is added to the index.
fn track_in_git(file: &Path) {
    let Some(dir) = file.parent() else { return };
    let _ = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "--intent-to-add", "--"])
        .arg(file)
        .output();
}

/// Rebuilds the system with `pkexec sketch-vpn rebuild`, which asks polkit for an administrator.
pub async fn rebuild() -> Result<(), String> {
    super::power::pkexec("sketch-vpn", &["rebuild"]).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines_are_parsed() {
        let text = "wg-home\tKEY=\t198.51.100.7:51820\t0.0.0.0/0,::/0\t1765000000\t2048\t1024\t25\nbad line\n";
        assert_eq!(
            parse_status(text),
            vec![PeerLive {
                interface: "wg-home".into(),
                public_key: "KEY=".into(),
                endpoint: "198.51.100.7:51820".into(),
                allowed_ips: vec!["0.0.0.0/0".into(), "::/0".into()],
                handshake: 1_765_000_000,
                rx: 2048,
                tx: 1024,
            }]
        );
    }

    #[test]
    fn hidden_peer_details_come_from_the_kernel() {
        let mut t = Tunnel {
            peers: vec![PeerInfo {
                public_key: "KEY=".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(t.carries_all(), None);
        t.live = parse_status("wg0\tKEY=\t192.0.2.1:51820\t0.0.0.0/0\t0\t0\t0\toff\n");
        t.complete_from_live();
        assert_eq!(t.peers[0].endpoint, "192.0.2.1:51820");
        assert_eq!(t.carries_all(), Some(true));
    }

    #[test]
    fn interface_names_fit_and_do_not_clash() {
        assert_eq!(interface_name("Home Router", &[]), "wg-homerouter");
        let long = interface_name("a-very-long-provider-name", &[]);
        assert_eq!(long, "wg-a-very-long-");
        assert_eq!(
            interface_name("a-very-long-provider-name", &[long]),
            "wg-a-very-lon-1"
        );
        assert_eq!(
            profile_name("/run/media/usb/office only.conf"),
            "officeonly"
        );
    }
}
