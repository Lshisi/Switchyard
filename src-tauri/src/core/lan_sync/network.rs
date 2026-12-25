//! LAN network interface enumeration, TUN/virtual filtering, ranking, and address normalization.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use crate::error::{AppError, AppResult};

use super::{LanAddressCandidate, DEFAULT_LAN_PORT};

#[derive(Debug, Clone)]
pub(super) struct RawLanInterface {
    pub(super) ip: Ipv4Addr,
    pub(super) interface_name: String,
    pub(super) description: String,
    pub(super) is_point_to_point: bool,
    pub(super) is_virtual_type: bool,
    pub(super) is_physical_type: bool,
    pub(super) has_gateway: bool,
}

/// Returns true for RFC 2544 benchmarking addresses (`198.18.0.0/15`), widely used by
/// proxy TUN / fake-ip virtual adapters (Clash, Mihomo, Surge, Sing-box, Shadowrocket).
pub fn is_tun_fake_ip(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

pub(super) fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && !is_tun_fake_ip(ip)
        && ip.octets()[0] < 224
}

fn is_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn contains_token(haystack: &str, token: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == token)
}

fn is_virtual_interface(
    name: &str,
    description: &str,
    is_point_to_point: bool,
    is_virtual_type: bool,
) -> bool {
    if is_point_to_point || is_virtual_type {
        return true;
    }
    let name_lower = name.trim().to_ascii_lowercase();
    let desc_lower = description.trim().to_ascii_lowercase();
    let combined = format!("{name_lower} {desc_lower}");

    const NAME_PREFIXES: &[&str] = &[
        "utun", "tun", "tap", "wg", "lo", "gif", "stf", "awdl", "llw", "anpi", "ap", "bridge",
        "vmnet", "vmenet", "veth", "virbr", "docker", "br-", "feth", "pdp_ip", "tailscale",
        "zt",
    ];
    if NAME_PREFIXES.iter().any(|p| name_lower.starts_with(p)) {
        return true;
    }

    const EXACT_NAMES: &[&str] = &["meta", "clash", "mihomo", "singbox", "sing-box", "surge"];
    if EXACT_NAMES.iter().any(|n| name_lower == *n) {
        return true;
    }

    const KEYWORDS: &[&str] = &[
        "wintun",
        "wireguard",
        "tailscale",
        "zerotier",
        "clash",
        "mihomo",
        "flclash",
        "sing-box",
        "singbox",
        "shadowrocket",
        "v2ray",
        "nekobox",
        "hiddify",
        "hyper-v",
        "vethernet",
        "vmware",
        "virtualbox",
        "vbox",
        "virtual",
        "wsl",
        "docker",
        "npcap",
        "loopback",
        "bluetooth",
        "蓝牙",
        "teredo",
        "isatap",
        "tap-windows",
        "openvpn",
        "nordlynx",
        "mullvad",
        "hamachi",
        "radmin",
        "pseudo",
    ];
    if KEYWORDS.iter().any(|kw| combined.contains(kw)) {
        return true;
    }

    contains_token(&combined, "vpn")
        || contains_token(&combined, "tun")
        || contains_token(&combined, "tap")
        || contains_token(&combined, "meta")
}

fn score_lan_interface(item: &RawLanInterface, is_virtual: bool) -> i32 {
    let mut score = 0i32;

    if !is_virtual {
        score += 1000;
    }
    if item.has_gateway {
        score += 300;
    }

    let name_lower = item.interface_name.trim().to_ascii_lowercase();
    if !is_virtual {
        if name_lower == "en0" {
            score += 130;
        } else if name_lower.starts_with("en")
            || name_lower.starts_with("eth")
            || name_lower.starts_with("wlan")
            || name_lower.starts_with("wlp")
            || name_lower.starts_with("wi-fi")
            || name_lower.starts_with("wifi")
            || name_lower.contains("以太网")
            || item.is_physical_type
        {
            score += 100;
        }
    }

    let [a, b, _, _] = item.ip.octets();
    if a == 192 && b == 168 {
        score += 80;
    } else if a == 10 {
        score += 70;
    } else if a == 172 && (16..=31).contains(&b) {
        score += 50;
    } else if is_cgnat_ipv4(item.ip) {
        score += 20;
    } else {
        score += 10;
    }

    score
}

pub(super) fn rank_lan_interfaces(raw: Vec<RawLanInterface>) -> Vec<LanAddressCandidate> {
    let mut scored: Vec<(i32, Ipv4Addr, LanAddressCandidate)> = raw
        .into_iter()
        .filter(|item| is_usable_lan_ipv4(item.ip))
        .map(|item| {
            let is_virtual = is_virtual_interface(
                &item.interface_name,
                &item.description,
                item.is_point_to_point,
                item.is_virtual_type,
            );
            let score = score_lan_interface(&item, is_virtual);
            let candidate = LanAddressCandidate {
                address: item.ip.to_string(),
                interface_name: item.interface_name,
                is_virtual,
            };
            (score, item.ip, candidate)
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, ip, candidate) in scored {
        if seen.insert(ip) {
            out.push(candidate);
        }
    }
    out
}

#[cfg(unix)]
fn collect_raw_lan_interfaces() -> Vec<RawLanInterface> {
    use std::ffi::CStr;

    let mut out = Vec::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` allocates a linked list of interface addresses freed by `freeifaddrs`.
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return out;
    }

    let mut cur = ifap;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node from `getifaddrs`.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;

        if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
            continue;
        }
        let flags = ifa.ifa_flags as i64;
        let is_up = (flags & i64::from(libc::IFF_UP)) != 0;
        let is_running = (flags & i64::from(libc::IFF_RUNNING)) != 0;
        let is_loopback = (flags & i64::from(libc::IFF_LOOPBACK)) != 0;
        if !is_up || !is_running || is_loopback {
            continue;
        }

        // SAFETY: `ifa_addr` is non-null; check `sa_family` before casting to `sockaddr_in`.
        let sa_family = unsafe { i32::from((*ifa.ifa_addr).sa_family) };
        if sa_family != libc::AF_INET {
            continue;
        }

        // SAFETY: `sa_family == AF_INET`, so `ifa_addr` points to a valid `sockaddr_in`.
        let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
        let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
        // SAFETY: `ifa_name` is a non-null C string owned by the `getifaddrs` list.
        let interface_name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        let is_point_to_point = (flags & i64::from(libc::IFF_POINTOPOINT)) != 0;

        out.push(RawLanInterface {
            ip,
            interface_name,
            description: String::new(),
            is_point_to_point,
            is_virtual_type: false,
            is_physical_type: false,
            has_gateway: false,
        });
    }

    // SAFETY: `ifap` was returned by `getifaddrs`.
    unsafe {
        libc::freeifaddrs(ifap);
    }
    out
}

#[cfg(windows)]
fn collect_raw_lan_interfaces() -> Vec<RawLanInterface> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
        GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
    const IF_TYPE_PROP_VIRTUAL: u32 = 53;
    const IF_TYPE_IEEE80211: u32 = 71;
    const IF_TYPE_TUNNEL: u32 = 131;

    let mut out = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;
    let family = u32::from(AF_INET.0);

    let mut buf_len: u32 = 16 * 1024;
    let mut backing: Vec<u64> = Vec::new();
    let mut succeeded = false;

    for _ in 0..4 {
        backing.resize((buf_len as usize).div_ceil(8), 0);
        let ptr = backing.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: `backing` is 8-byte aligned and sized to at least `buf_len` bytes.
        let ret = unsafe { GetAdaptersAddresses(family, flags, None, Some(ptr), &mut buf_len) };
        if ret == ERROR_SUCCESS.0 {
            succeeded = true;
            break;
        }
        if ret != ERROR_BUFFER_OVERFLOW.0 {
            return out;
        }
    }

    if !succeeded {
        return out;
    }

    let mut adapter_ptr = backing.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !adapter_ptr.is_null() {
        // SAFETY: `adapter_ptr` points inside `backing` populated by `GetAdaptersAddresses`.
        let adapter = unsafe { &*adapter_ptr };
        adapter_ptr = adapter.Next;

        if adapter.OperStatus != IfOperStatusUp || adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            continue;
        }

        // SAFETY: `FriendlyName` and `Description` are null-terminated UTF-16 pointers from Win32.
        let interface_name = unsafe { adapter.FriendlyName.to_string() }.unwrap_or_default();
        let description = unsafe { adapter.Description.to_string() }.unwrap_or_default();
        let is_virtual_type =
            matches!(adapter.IfType, IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL);
        let is_physical_type =
            matches!(adapter.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211);
        let has_gateway = !adapter.FirstGatewayAddress.is_null();

        let mut unicast_ptr = adapter.FirstUnicastAddress;
        while !unicast_ptr.is_null() {
            // SAFETY: `unicast_ptr` is a valid node inside `backing`.
            let unicast = unsafe { unicast_ptr.read_unaligned() };
            unicast_ptr = unicast.Next;

            let sock_ptr = unicast.Address.lpSockaddr;
            if sock_ptr.is_null() {
                continue;
            }
            // SAFETY: `sock_ptr` is a valid `SOCKADDR` owned by `backing`.
            let sa_family = unsafe { (*sock_ptr).sa_family };
            if sa_family != AF_INET {
                continue;
            }
            // SAFETY: `sa_family == AF_INET`, so `sock_ptr` points to a `SOCKADDR_IN`.
            let sin = unsafe { (sock_ptr as *const SOCKADDR_IN).read_unaligned() };
            // SAFETY: Reading `S_addr` field of `IN_ADDR` union for IPv4 address.
            let raw_addr = unsafe { sin.sin_addr.S_un.S_addr };
            let ip = Ipv4Addr::from(raw_addr.to_ne_bytes());

            out.push(RawLanInterface {
                ip,
                interface_name: interface_name.clone(),
                description: description.clone(),
                is_point_to_point: false,
                is_virtual_type,
                is_physical_type,
                has_gateway,
            });
        }
    }

    out
}

#[cfg(not(any(unix, windows)))]
fn collect_raw_lan_interfaces() -> Vec<RawLanInterface> {
    Vec::new()
}

fn udp_route_fallback_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if is_usable_lan_ipv4(ip) => Some(ip),
        _ => None,
    }
}

/// Enumerates and ranks usable LAN IPv4 addresses on this machine, filtering out loopback,
/// link-local, and proxy TUN/fake-ip (`198.18.0.0/15`) adapters and prioritizing physical NICs.
pub fn detect_lan_ipv4_candidates() -> Vec<LanAddressCandidate> {
    let mut candidates = rank_lan_interfaces(collect_raw_lan_interfaces());

    if candidates.is_empty() {
        let networks = sysinfo::Networks::new_with_refreshed_list();
        let fallback_raw: Vec<RawLanInterface> = networks
            .iter()
            .flat_map(|(name, data)| {
                data.ip_networks().iter().filter_map(move |net| match net.addr {
                    IpAddr::V4(ip) => Some(RawLanInterface {
                        ip,
                        interface_name: name.clone(),
                        description: String::new(),
                        is_point_to_point: false,
                        is_virtual_type: false,
                        is_physical_type: false,
                        has_gateway: false,
                    }),
                    IpAddr::V6(_) => None,
                })
            })
            .collect();
        candidates = rank_lan_interfaces(fallback_raw);
    }

    if candidates.is_empty() {
        if let Some(ip) = udp_route_fallback_ipv4() {
            candidates.push(LanAddressCandidate {
                address: ip.to_string(),
                interface_name: "default".to_owned(),
                is_virtual: false,
            });
        }
    }

    candidates
}

/// Detects the machine's primary non-loopback, non-TUN LAN IPv4 address for display to the user.
pub fn detect_lan_ipv4() -> String {
    detect_lan_ipv4_candidates()
        .into_iter()
        .next()
        .map(|c| c.address)
        .unwrap_or_else(|| "127.0.0.1".to_owned())
}

/// Normalizes a user-supplied LAN peer address (`host[:port]`), automatically appending the
/// default Switchyard LAN port (`38420`) when omitted and rejecting proxy TUN `198.18.x.x` IPs.
pub fn normalize_peer_addr(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim().replace('：', ":");
    let no_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("HTTP://"))
        .or_else(|| trimmed.strip_prefix("https://"))
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
        .unwrap_or(&trimmed);
    let authority = no_scheme.split('/').next().unwrap_or("").trim();

    if authority.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "请输入对方局域网地址（如 192.168.1.10:{DEFAULT_LAN_PORT}）"
        )));
    }

    let (host, port) = if authority.starts_with('[') {
        if let Some(end) = authority.find(']') {
            let host_part = &authority[..=end];
            let rest = &authority[end + 1..];
            if let Some(port_str) = rest.strip_prefix(':') {
                let parsed = port_str.parse::<u16>().map_err(|_| {
                    AppError::InvalidInput(format!("局域网端口无效: {port_str}"))
                })?;
                (host_part, parsed)
            } else {
                (host_part, DEFAULT_LAN_PORT)
            }
        } else {
            return Err(AppError::InvalidInput("局域网地址格式无效".to_owned()));
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.trim().is_empty() {
            return Err(AppError::InvalidInput("局域网地址缺少主机 IP".to_owned()));
        }
        let parsed = p
            .trim()
            .parse::<u16>()
            .map_err(|_| AppError::InvalidInput(format!("局域网端口无效: {p}")))?;
        (h.trim(), parsed)
    } else {
        (authority, DEFAULT_LAN_PORT)
    };

    if let Ok(ipv4) = host.parse::<Ipv4Addr>() {
        if is_tun_fake_ip(ipv4) {
            return Err(AppError::InvalidInput(
                "198.18.x.x 是代理软件（Clash/Mihomo 等）的 TUN 虚拟网卡地址，无法跨设备配对；请填写对方的真实局域网 IP（如 192.168.x.x 或 10.x.x.x）".to_owned(),
            ));
        }
    }

    Ok(format!("{host}:{port}"))
}

pub fn local_device_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Switchyard-{}", std::env::consts::OS))
}
