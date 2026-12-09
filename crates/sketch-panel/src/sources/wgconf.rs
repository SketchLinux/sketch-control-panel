//! WireGuard `.conf` files as VPN providers and `wg-quick` write them. The
//! parser checks each line and reports problems by line number, so the VPN
//! sheet can say what to fix before anything reaches NetworkManager.

use std::fmt;
use std::net::IpAddr;

/// A value that must never be shown or logged, such as a private key.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// An address with its prefix length, such as `10.66.0.2/32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Cidr {
    fn parse(s: &str) -> Option<Self> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = a.trim().parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            Some(p) => p.trim().parse::<u8>().ok().filter(|p| *p <= max)?,
            None => max,
        };
        Some(Self { addr, prefix })
    }

    pub fn is_default(&self) -> bool {
        self.prefix == 0
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Interface {
    pub private_key: Secret,
    pub addresses: Vec<Cidr>,
    pub dns: Vec<IpAddr>,
    /// Names in `DNS =` that are not addresses; wg-quick uses them as search domains.
    pub dns_search: Vec<String>,
    pub listen_port: Option<u16>,
    pub mtu: Option<u32>,
    pub fwmark: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Peer {
    pub public_key: String,
    pub preshared_key: Option<Secret>,
    pub endpoint: String,
    pub allowed_ips: Vec<Cidr>,
    pub keepalive: Option<u16>,
}

#[derive(Debug, Clone, Default)]
pub struct Conf {
    pub interface: Interface,
    pub peers: Vec<Peer>,
}

impl Conf {
    /// True when a peer takes the IPv4 default route, so all traffic goes through the tunnel.
    pub fn carries_all(&self) -> bool {
        self.peers
            .iter()
            .flat_map(|p| &p.allowed_ips)
            .any(|c| c.is_default() && c.addr.is_ipv4())
    }
}

/// A WireGuard key: 32 bytes in base64, so 43 characters and `=`, where the
/// last character carries only 4 bits.
pub fn is_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 44
        && b[43] == b'='
        && b[..43]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/')
        && b"AEIMQUYcgkosw048".contains(&b[42])
}

/// `host:port` or `[v6]:port`.
fn is_endpoint(s: &str) -> bool {
    let Some((host, port)) = s.rsplit_once(':') else {
        return false;
    };
    let port_ok = port.parse::<u16>().is_ok_and(|p| p > 0);
    let host_ok = if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        v6.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        !host.is_empty()
            && host.len() <= 253
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    };
    port_ok && host_ok
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    None,
    Interface,
    Peer,
}

/// Parses a `.conf`. On failure, returns one message per problem, in line order.
pub fn parse(text: &str) -> Result<Conf, Vec<String>> {
    let mut conf = Conf::default();
    let mut errors = Vec::new();
    let mut section = Section::None;
    let mut seen_interface = false;
    // Line numbers of the keys that may appear once per section.
    let mut private_key_line = None;
    let mut address_seen = false;
    let mut peer_lines: Vec<PeerLines> = Vec::new();

    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            match name.trim().to_ascii_lowercase().as_str() {
                "interface" if seen_interface => {
                    errors.push(format!(
                        "line {n}: there is more than one [Interface] section."
                    ));
                    section = Section::Interface;
                }
                "interface" => {
                    seen_interface = true;
                    section = Section::Interface;
                }
                "peer" => {
                    conf.peers.push(Peer::default());
                    peer_lines.push(PeerLines {
                        header: n,
                        ..Default::default()
                    });
                    section = Section::Peer;
                }
                _ => errors.push(format!(
                    "line {n}: [{}] is not a WireGuard section; use [Interface] or [Peer].",
                    name.trim()
                )),
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            errors.push(format!(
                "line {n}: \"{}\" is not a key = value line.",
                short(line)
            ));
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let lower = key.to_ascii_lowercase();
        match lower.as_str() {
            "preup" | "postup" | "predown" | "postdown" => {
                errors.push(format!(
                    "line {n}: {key} is not supported; NetworkManager does not run scripts."
                ));
                continue;
            }
            "saveconfig" | "table" => {
                errors.push(format!(
                    "line {n}: {key} is a wg-quick setting that NetworkManager does not support."
                ));
                continue;
            }
            _ => {}
        }
        match section {
            Section::None => errors.push(format!(
                "line {n}: {key} is outside a section; put it under [Interface] or [Peer]."
            )),
            Section::Interface => {
                let ifc = &mut conf.interface;
                match lower.as_str() {
                    "privatekey" => {
                        if private_key_line.is_some() {
                            errors.push(format!("line {n}: PrivateKey is given more than once."));
                        } else if !is_key(value) {
                            errors.push(format!(
                                "line {n}: PrivateKey is not a WireGuard key (44 characters of base64)."
                            ));
                        }
                        private_key_line = Some(n);
                        ifc.private_key = Secret::new(value);
                    }
                    "address" => {
                        address_seen = true;
                        list(value, n, "Address", &mut ifc.addresses, &mut errors);
                    }
                    "dns" => {
                        for item in items(value) {
                            match item.parse::<IpAddr>() {
                                Ok(ip) => ifc.dns.push(ip),
                                Err(_) if is_domain(item) => ifc.dns_search.push(item.to_owned()),
                                Err(_) => errors.push(format!(
                                    "line {n}: DNS \"{}\" is not an address or a domain.",
                                    short(item)
                                )),
                            }
                        }
                    }
                    "listenport" => {
                        number(value, n, "ListenPort", &mut ifc.listen_port, &mut errors)
                    }
                    "mtu" => number(value, n, "MTU", &mut ifc.mtu, &mut errors),
                    "fwmark" => {
                        if value.eq_ignore_ascii_case("off") {
                            ifc.fwmark = None;
                        } else {
                            let v = value
                                .strip_prefix("0x")
                                .map(|h| u32::from_str_radix(h, 16).ok())
                                .unwrap_or_else(|| value.parse().ok());
                            match v {
                                Some(v) => ifc.fwmark = Some(v),
                                None => errors
                                    .push(format!("line {n}: FwMark must be a number or off.")),
                            }
                        }
                    }
                    _ => errors.push(format!("line {n}: {key} is not a setting of [Interface].")),
                }
            }
            Section::Peer => {
                let (Some(p), Some(pl)) = (conf.peers.last_mut(), peer_lines.last_mut()) else {
                    continue;
                };
                match lower.as_str() {
                    "publickey" => {
                        if pl.public_key.is_some() {
                            errors.push(format!("line {n}: PublicKey is given more than once."));
                        } else if !is_key(value) {
                            errors.push(format!(
                                "line {n}: PublicKey is not a WireGuard key (44 characters of base64)."
                            ));
                        }
                        pl.public_key = Some(n);
                        p.public_key = value.to_owned();
                    }
                    "presharedkey" => {
                        if !is_key(value) {
                            errors.push(format!(
                                "line {n}: PresharedKey is not a WireGuard key (44 characters of base64)."
                            ));
                        }
                        p.preshared_key = Some(Secret::new(value));
                    }
                    "endpoint" => {
                        if pl.endpoint.is_some() {
                            errors.push(format!("line {n}: Endpoint is given more than once."));
                        } else if !is_endpoint(value) {
                            errors.push(format!(
                                "line {n}: Endpoint must be host:port, for example vpn.example.net:51820."
                            ));
                        }
                        pl.endpoint = Some(n);
                        p.endpoint = value.to_owned();
                    }
                    "allowedips" => {
                        pl.allowed_ips = true;
                        list(value, n, "AllowedIPs", &mut p.allowed_ips, &mut errors);
                    }
                    "persistentkeepalive" => {
                        if value.eq_ignore_ascii_case("off") {
                            p.keepalive = None;
                        } else {
                            number(
                                value,
                                n,
                                "PersistentKeepalive",
                                &mut p.keepalive,
                                &mut errors,
                            )
                        }
                    }
                    _ => errors.push(format!("line {n}: {key} is not a setting of [Peer].")),
                }
            }
        }
    }

    if !seen_interface {
        errors.push("The [Interface] section is missing.".into());
    } else {
        if private_key_line.is_none() {
            errors.push("[Interface]: PrivateKey is missing.".into());
        }
        if !address_seen {
            errors.push("[Interface]: Address is missing.".into());
        }
    }
    if conf.peers.is_empty() {
        errors.push("A [Peer] section is missing.".into());
    }
    for pl in &peer_lines {
        let h = pl.header;
        if pl.public_key.is_none() {
            errors.push(format!("[Peer] at line {h}: PublicKey is missing."));
        }
        if pl.endpoint.is_none() {
            errors.push(format!("[Peer] at line {h}: Endpoint is missing."));
        }
        if !pl.allowed_ips {
            errors.push(format!("[Peer] at line {h}: AllowedIPs is missing."));
        }
    }
    if errors.is_empty() {
        Ok(conf)
    } else {
        Err(errors)
    }
}

#[derive(Default)]
struct PeerLines {
    header: usize,
    public_key: Option<usize>,
    endpoint: Option<usize>,
    allowed_ips: bool,
}

fn items(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(str::trim).filter(|s| !s.is_empty())
}

fn list(value: &str, n: usize, key: &str, out: &mut Vec<Cidr>, errors: &mut Vec<String>) {
    for item in items(value) {
        match Cidr::parse(item) {
            Some(c) => out.push(c),
            None => errors.push(format!(
                "line {n}: {key} \"{}\" is not an address with a prefix, such as 10.0.0.2/32.",
                short(item)
            )),
        }
    }
}

fn number<T: std::str::FromStr>(
    value: &str,
    n: usize,
    key: &str,
    out: &mut Option<T>,
    errors: &mut Vec<String>,
) {
    match value.parse() {
        Ok(v) => *out = Some(v),
        Err(_) => errors.push(format!("line {n}: {key} must be a number.")),
    }
}

fn is_domain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.chars().any(|c| c.is_ascii_alphabetic())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// Quoted input is cut short so a pasted key never fills a message.
fn short(s: &str) -> String {
    if s.chars().count() > 24 {
        s.chars().take(23).chain(['…']).collect()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIV: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    const PUB: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";

    fn conf(body: &str) -> String {
        format!(
            "[Interface]\nPrivateKey = {PRIV}\nAddress = 10.66.0.2/32, fd66::2/128\nDNS = 10.66.0.1, corp.example\n\n[Peer]\nPublicKey = {PUB}\n{body}"
        )
    }

    #[test]
    fn parses_a_full_tunnel() {
        let text = conf(
            "AllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = vpn.example.net:51820 # provider\nPersistentKeepalive = 25\n",
        );
        let c = parse(&text).unwrap_or_default();
        assert_eq!(c.interface.private_key.expose(), PRIV);
        assert_eq!(c.interface.addresses.len(), 2);
        assert_eq!(
            c.interface.dns,
            vec![
                "10.66.0.1"
                    .parse::<IpAddr>()
                    .unwrap_or(IpAddr::from([0; 4]))
            ]
        );
        assert_eq!(c.interface.dns_search, vec!["corp.example"]);
        assert_eq!(c.peers[0].endpoint, "vpn.example.net:51820");
        assert_eq!(c.peers[0].keepalive, Some(25));
        assert!(c.carries_all());
    }

    #[test]
    fn split_tunnel_does_not_carry_all() {
        let text = conf("AllowedIPs = 172.20.0.0/16\nEndpoint = [2001:db8::1]:51820\n");
        let c = parse(&text);
        assert!(c.as_ref().is_ok_and(|c| !c.carries_all()), "{c:?}");
    }

    #[test]
    fn reports_problems_by_line() {
        let text = "[Interface]\nPrivateKey = abc\nAddress = 10.0.0.300/32\nPostUp = iptables -A\n[Peer]\nPublicKey = nope\nEndpoint = vpn.example.net\n";
        let errs = parse(text).err().unwrap_or_default();
        assert_eq!(
            errs,
            vec![
                "line 2: PrivateKey is not a WireGuard key (44 characters of base64).",
                "line 3: Address \"10.0.0.300/32\" is not an address with a prefix, such as 10.0.0.2/32.",
                "line 4: PostUp is not supported; NetworkManager does not run scripts.",
                "line 6: PublicKey is not a WireGuard key (44 characters of base64).",
                "line 7: Endpoint must be host:port, for example vpn.example.net:51820.",
                "[Peer] at line 5: AllowedIPs is missing.",
            ]
        );
    }

    #[test]
    fn reports_missing_sections_and_stray_lines() {
        let errs = parse("hello\nKey = 1\n").err().unwrap_or_default();
        assert_eq!(errs[0], "line 1: \"hello\" is not a key = value line.");
        assert_eq!(
            errs[1],
            "line 2: Key is outside a section; put it under [Interface] or [Peer]."
        );
        assert!(errs.contains(&"The [Interface] section is missing.".to_owned()));
        assert!(errs.contains(&"A [Peer] section is missing.".to_owned()));
    }

    #[test]
    fn keys_are_checked_for_their_last_character() {
        assert!(is_key(PRIV));
        // 'B' would set bits that 32 bytes do not have.
        assert!(!is_key("yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmB="));
    }

    #[test]
    fn secrets_are_not_printed() {
        let text = conf("AllowedIPs = 0.0.0.0/0\nEndpoint = vpn.example.net:51820\n");
        let shown = format!("{:?}", parse(&text));
        assert!(!shown.contains(PRIV));
    }
}
