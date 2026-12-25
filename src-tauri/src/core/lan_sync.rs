use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Mutex;
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, CodexActiveMode, CodexCredentialBlob,
    CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::core::db::Database;
use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};
use crate::models::{
    AccountSecretNote, CreateAccountRequest, CreateProviderRequest, PairedPeerSummary,
    PlatformKind,
};
use uuid::Uuid;

pub const DEFAULT_LAN_PORT: u16 = 38_420;
pub const LAN_PEER_KEY_KIND: &str = "lan_peer_shared_key";
const PAIRING_TTL_SECS: i64 = 5 * 60;
const MAX_PACKET_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAddressCandidate {
    pub address: String,
    pub interface_name: String,
    pub is_virtual: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncStatus {
    pub running: bool,
    pub device_id: String,
    pub device_name: String,
    pub local_address: String,
    pub candidate_addresses: Vec<LanAddressCandidate>,
    pub port: u16,
    pub active_pairing_code: Option<String>,
    pub pairing_expires_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ActivePairingWindow {
    pub code: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Default)]
pub struct LanSyncRuntime {
    pub server_stop: Mutex<Option<watch::Sender<bool>>>,
    pub listening_port: Mutex<Option<u16>>,
    pub active_pairing: Mutex<Option<ActivePairingWindow>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairRequestEnvelope {
    sender_device_id: String,
    sender_device_name: String,
    sender_os: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sender_listen_port: Option<u16>,
    salt_b64: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairSecretInner {
    shared_key_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairResponseBody {
    device_id: String,
    device_name: String,
    os: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EncryptedSyncPacket {
    sender_device_id: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncBundle {
    pub sender_device_name: String,
    pub active_codex_identity: Option<String>,
    pub providers: Vec<SyncedProviderItem>,
    pub accounts: Vec<SyncedAccountItem>,
    pub generated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedProviderItem {
    pub name: String,
    pub protocol: String,
    pub wire_api: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedAccountItem {
    pub platform: PlatformKind,
    pub email: String,
    pub plan_type: Option<String>,
    pub note: Option<String>,
    pub secret_note: Option<AccountSecretNote>,
    /// Populated ONLY for Codex when `sync_codex_oauth` is explicitly enabled; never sent for Antigravity.
    pub codex_oauth: Option<CodexCredentialBlob>,
    pub token_generation: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncApplyReport {
    pub peer_name: String,
    pub imported_providers: usize,
    pub imported_accounts: usize,
    pub updated_notes: usize,
    pub updated_codex_oauth: usize,
    pub peer_active_codex: Option<String>,
}

#[derive(Debug, Clone)]
struct RawLanInterface {
    ip: Ipv4Addr,
    interface_name: String,
    description: String,
    is_point_to_point: bool,
    is_virtual_type: bool,
    is_physical_type: bool,
    has_gateway: bool,
}

/// Returns true for RFC 2544 benchmarking addresses (`198.18.0.0/15`), widely used by
/// proxy TUN / fake-ip virtual adapters (Clash, Mihomo, Surge, Sing-box, Shadowrocket).
pub fn is_tun_fake_ip(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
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

fn rank_lan_interfaces(raw: Vec<RawLanInterface>) -> Vec<LanAddressCandidate> {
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
    let authority = no_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .trim();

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

pub fn generate_6digit_code() -> (String, DateTime<Utc>) {
    let mut bytes = [0u8; 4];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let num = u32::from_be_bytes(bytes) % 1_000_000;
    let code = format!("{num:06}");
    let expires = Utc::now() + chrono::Duration::seconds(PAIRING_TTL_SECS);
    (code, expires)
}

pub fn peer_vault_key_ref(device_id: &str) -> String {
    let clean: String = device_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(32)
        .collect();
    format!("lan_peer_{clean}")
}

fn derive_pairing_key(code: &str, salt: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"switchyard-lan-pair-v1:");
    hasher.update(code.trim().as_bytes());
    hasher.update(b":");
    hasher.update(salt);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn encrypt_with_key(key: &[u8; 32], plaintext: &[u8]) -> AppResult<(String, String)> {
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| AppError::Vault("初始化局域网加密器失败".to_owned()))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| AppError::Vault("加密局域网同步载荷失败".to_owned()))?;
    Ok((B64.encode(nonce_bytes), B64.encode(ciphertext)))
}

pub fn decrypt_with_key(
    key: &[u8; 32],
    nonce_b64: &str,
    ciphertext_b64: &str,
) -> AppResult<Vec<u8>> {
    let nonce_bytes = B64
        .decode(nonce_b64)
        .map_err(|_| AppError::Vault("同步包随机数格式无效".to_owned()))?;
    if nonce_bytes.len() != 12 {
        return Err(AppError::Vault("同步包随机数长度无效".to_owned()));
    }
    let ciphertext = B64
        .decode(ciphertext_b64)
        .map_err(|_| AppError::Vault("同步包密文格式无效".to_owned()))?;
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| AppError::Vault("初始化局域网解密器失败".to_owned()))?;
    cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
        .map_err(|_| AppError::Vault("局域网数据包解密或配对码校验失败".to_owned()))
}

/// Exports a tiered local sync bundle according to the peer's policy flags.
pub fn export_sync_bundle(
    db: &Database,
    vault: &LocalVault,
    peer: &PairedPeerSummary,
) -> AppResult<LanSyncBundle> {
    let mut bundle = LanSyncBundle {
        sender_device_name: local_device_name(),
        active_codex_identity: match detect_codex_active_mode(&default_codex_home()) {
            CodexActiveMode::Official {
                canonical_identity, ..
            } => canonical_identity,
            _ => None,
        },
        providers: Vec::new(),
        accounts: Vec::new(),
        generated_at: Utc::now().to_rfc3339(),
    };

    if peer.sync_providers {
        let all_models = db.list_models()?;
        for p in db.list_providers()? {
            let (_, cred_ref) = db.get_provider_with_cred_ref(&p.id)?;
            let api_key = match cred_ref {
                Some(ref r) => vault.unseal::<String>(r, "provider_api_key")?,
                None => None,
            };
            let models: Vec<String> = all_models
                .iter()
                .filter(|m| m.source_type == "provider" && m.source_id == p.id)
                .map(|m| m.model_id.clone())
                .collect();
            bundle.providers.push(SyncedProviderItem {
                name: p.name,
                protocol: p.protocol,
                wire_api: p.wire_api,
                base_url: p.base_url,
                api_key,
                models,
            });
        }
    }

    if peer.sync_secret_notes || peer.sync_codex_oauth {
        for acc in db.list_accounts()? {
            let secret_note = if peer.sync_secret_notes {
                let (_, secret_ref) = db.get_account_note_meta(&acc.id)?;
                vault.unseal::<AccountSecretNote>(&secret_ref, "account_secret_note")?
            } else {
                None
            };

            // Antigravity Desktop native sessions are NEVER copied cross-machine to protect against Google risk controls.
            let codex_oauth = if peer.sync_codex_oauth && acc.platform == PlatformKind::Codex {
                let (_, cred_ref) = db.get_account_credential_meta(&acc.id)?;
                match cred_ref {
                    Some(ref r) => vault.unseal::<CodexCredentialBlob>(r, CODEX_VAULT_CREDENTIAL_KIND)?,
                    None => None,
                }
            } else {
                None
            };

            bundle.accounts.push(SyncedAccountItem {
                platform: acc.platform,
                email: acc.email,
                plan_type: acc.plan_type,
                note: acc.note,
                secret_note,
                codex_oauth,
                token_generation: acc.token_generation,
            });
        }
    }

    Ok(bundle)
}

/// Applies a verified, decrypted LAN sync bundle into local SQLite & Vault with deduplication
/// and token-generation monotonicity protection.
pub fn apply_sync_bundle(
    db: &Database,
    vault: &LocalVault,
    peer: &PairedPeerSummary,
    bundle: LanSyncBundle,
) -> AppResult<LanSyncApplyReport> {
    let mut imported_providers = 0;
    let mut imported_accounts = 0;
    let mut updated_notes = 0;
    let mut updated_codex_oauth = 0;

    if peer.sync_providers {
        let existing_providers = db.list_providers()?;
        for item in bundle.providers {
            if let Some(found) = existing_providers
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(&item.name))
            {
                if !item.models.is_empty() {
                    let _ = db.upsert_provider_models(&found.id, &item.models);
                }
                continue;
            }
            let cred_ref = if let Some(ref key) = item.api_key {
                let r = format!("prv_key_{}", Uuid::new_v4().simple());
                vault.seal(&r, "provider_api_key", key)?;
                Some(r)
            } else {
                None
            };
            let created = db.create_provider(
                &CreateProviderRequest {
                    name: item.name,
                    protocol: item.protocol,
                    wire_api: item.wire_api,
                    base_url: item.base_url,
                    api_key: None,
                    models: None,
                    model_configs: None,
                },
                cred_ref.as_deref(),
            )?;
            if !item.models.is_empty() {
                let _ = db.upsert_provider_models(&created.id, &item.models);
            }
            imported_providers += 1;
        }
    }

    if peer.sync_secret_notes || peer.sync_codex_oauth {
        let existing_accounts = db.list_accounts()?;
        for item in bundle.accounts {
            let canonical = item.email.trim().to_ascii_lowercase();
            let existing = existing_accounts
                .iter()
                .find(|a| a.platform == item.platform && a.canonical_identity == canonical);

            let (account_id, local_gen) = if let Some(found) = existing {
                (found.id.clone(), found.token_generation)
            } else {
                let created = db.create_account(&CreateAccountRequest {
                    platform: item.platform,
                    email: item.email.clone(),
                    display_name: None,
                    plan_type: item.plan_type.clone(),
                    note: item.note.clone(),
                })?;
                imported_accounts += 1;
                (created.id, 0)
            };

            if peer.sync_secret_notes {
                if let Some(secret) = item.secret_note {
                    let mut clean = secret.normalized();
                    if clean.has_any_sensitive() {
                        let (existing_note, secret_ref) = db.get_account_note_meta(&account_id)?;
                        clean.updated_at = Some(Utc::now().to_rfc3339());
                        vault.seal(&secret_ref, "account_secret_note", &clean)?;
                        let merged_note = item.note.clone().or(existing_note);
                        db.update_account_note_summary(
                            &account_id,
                            merged_note.as_deref(),
                            &secret_ref,
                            clean.has_password(),
                            clean.has_2fa(),
                            clean.has_any_sensitive(),
                        )?;
                        updated_notes += 1;
                    }
                }
            }

            if peer.sync_codex_oauth && item.platform == PlatformKind::Codex {
                if let Some(blob) = item.codex_oauth {
                    if item.token_generation >= local_gen {
                        let (_, cred_ref) = db.upsert_oauth_account(
                            PlatformKind::Codex,
                            &item.email,
                            item.plan_type.as_deref(),
                        )?;
                        vault.seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &blob)?;
                        updated_codex_oauth += 1;
                    }
                }
            }
        }
    }

    Ok(LanSyncApplyReport {
        peer_name: peer.device_name.clone(),
        imported_providers,
        imported_accounts,
        updated_notes,
        updated_codex_oauth,
        peer_active_codex: bundle.active_codex_identity,
    })
}

/// Client side: initiates encrypted pairing with a peer's LAN address and 6-digit pairing code.
pub async fn client_pair_with_peer(
    local_device_id: &str,
    local_listen_port: Option<u16>,
    peer_addr: &str,
    code: &str,
) -> AppResult<(String, String, String, [u8; 32])> {
    let clean_addr = normalize_peer_addr(peer_addr)?;
    let mut salt = [0u8; 16];
    let mut shared_key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    rand::rngs::OsRng.fill_bytes(&mut shared_key);

    let pair_key = derive_pairing_key(code, &salt);
    let inner = serde_json::to_vec(&PairSecretInner {
        shared_key_b64: B64.encode(shared_key),
    })?;
    let (nonce_b64, ciphertext_b64) = encrypt_with_key(&pair_key, &inner)?;

    let req_body = PairRequestEnvelope {
        sender_device_id: local_device_id.to_owned(),
        sender_device_name: local_device_name(),
        sender_os: std::env::consts::OS.to_owned(),
        sender_listen_port: local_listen_port,
        salt_b64: B64.encode(salt),
        nonce_b64,
        ciphertext_b64,
    };

    // Bypass system/env HTTP proxies so local LAN requests always connect directly.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建配对请求失败: {e}")))?;
    let resp = client
        .post(format!("http://{clean_addr}/pair"))
        .json(&req_body)
        .send()
        .await
        .map_err(|e| {
            AppError::InvalidInput(format!(
                "无法连接对方局域网服务 ({clean_addr})，请确认对方已开启局域网共享、两台设备在同一局域网且防火墙放行端口: {e}"
            ))
        })?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::InvalidInput(format!(
            "配对被拒绝 (HTTP {}): {}",
            status.as_u16(),
            text.trim()
        )));
    }

    let parsed: PairResponseBody = serde_json::from_str(&text)?;
    let verified_ack = decrypt_with_key(&shared_key, &parsed.nonce_b64, &parsed.ciphertext_b64)?;
    if verified_ack != b"switchyard-pair-ok" {
        return Err(AppError::Vault("配对确认签名无效".to_owned()));
    }

    Ok((parsed.device_id, parsed.device_name, parsed.os, shared_key))
}

/// Client side: performs bidirectional encrypted sync with a paired peer.
pub async fn client_exchange_sync_bundle(
    local_device_id: &str,
    peer_addr: &str,
    shared_key: &[u8; 32],
    outbound_bundle: &LanSyncBundle,
) -> AppResult<LanSyncBundle> {
    let clean_addr = normalize_peer_addr(peer_addr)?;
    let plain = serde_json::to_vec(outbound_bundle)?;
    let (nonce_b64, ciphertext_b64) = encrypt_with_key(shared_key, &plain)?;

    let packet = EncryptedSyncPacket {
        sender_device_id: local_device_id.to_owned(),
        nonce_b64,
        ciphertext_b64,
    };

    // Bypass system/env HTTP proxies so local LAN sync always connects directly.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建同步请求失败: {e}")))?;
    let resp = client
        .post(format!("http://{clean_addr}/sync"))
        .json(&packet)
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("连接局域网设备失败 ({clean_addr}): {e}")))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::InvalidInput(format!(
            "局域网同步被拒绝 (HTTP {}): {}",
            status.as_u16(),
            text.trim()
        )));
    }

    let reply: EncryptedSyncPacket = serde_json::from_str(&text)?;
    let decrypted = decrypt_with_key(shared_key, &reply.nonce_b64, &reply.ciphertext_b64)?;
    let inbound: LanSyncBundle = serde_json::from_slice(&decrypted)?;
    Ok(inbound)
}

/// Minimal async HTTP/1.1 listener serving `/pair` and `/sync` for Switchyard LAN sync.
pub async fn run_lan_server<F>(
    listener: TcpListener,
    mut stop_rx: watch::Receiver<bool>,
    handler: F,
) where
    F: Fn(&str, &str, SocketAddr) -> Result<String, (u16, String)> + Send + Sync + 'static,
{
    let handler = std::sync::Arc::new(handler);
    loop {
        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, remote_addr)) = accepted else { continue };
                let h = std::sync::Arc::clone(&handler);
                tokio::spawn(async move {
                    let _ = handle_tcp_connection(stream, remote_addr, h).await;
                });
            }
        }
    }
}

async fn handle_tcp_connection<F>(
    mut stream: TcpStream,
    remote_addr: SocketAddr,
    handler: std::sync::Arc<F>,
) -> std::io::Result<()>
where
    F: Fn(&str, &str, SocketAddr) -> Result<String, (u16, String)>,
{
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    while buf.len() < MAX_PACKET_BYTES {
        let Ok(read_res) =
            tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk)).await
        else {
            return Ok(());
        };
        let n = read_res?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&buf[..pos]);
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if buf.len() >= end + content_length {
                break;
            }
        }
    }

    let Some(end) = header_end else {
        return Ok(());
    };
    let head = String::from_utf8_lossy(&buf[..end]);
    let first_line = head.lines().next().unwrap_or_default();
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let body_slice = &buf[end..buf.len().min(end + content_length)];
    let body_str = String::from_utf8_lossy(body_slice);

    let (status, resp_body) = match handler(path, &body_str, remote_addr) {
        Ok(json) => (200u16, json),
        Err((code, msg)) => (code, msg),
    };
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

/// Server-side handler for `/pair`: verifies active 6-digit code, decrypts shared key, stores peer.
pub fn handle_server_pair(
    local_device_id: &str,
    active_window: Option<&ActivePairingWindow>,
    db: &Database,
    vault: &LocalVault,
    body_json: &str,
    remote_ip: Option<IpAddr>,
) -> Result<String, (u16, String)> {
    let Some(window) = active_window else {
        return Err((403, "当前未开启配对码".to_owned()));
    };
    if Utc::now() > window.expires_at {
        return Err((403, "配对码已过期，请重新生成".to_owned()));
    }

    let req: PairRequestEnvelope =
        serde_json::from_str(body_json).map_err(|_| (400, "配对请求格式无效".to_owned()))?;
    let salt = B64
        .decode(&req.salt_b64)
        .map_err(|_| (400, "盐值编码无效".to_owned()))?;
    let pair_key = derive_pairing_key(&window.code, &salt);
    let plain = decrypt_with_key(&pair_key, &req.nonce_b64, &req.ciphertext_b64)
        .map_err(|_| (401, "配对码错误".to_owned()))?;
    let inner: PairSecretInner =
        serde_json::from_slice(&plain).map_err(|_| (400, "共享密钥格式无效".to_owned()))?;
    let key_vec = B64
        .decode(&inner.shared_key_b64)
        .map_err(|_| (400, "共享密钥解码失败".to_owned()))?;
    if key_vec.len() != 32 {
        return Err((400, "共享密钥长度无效".to_owned()));
    }
    let mut shared_key = [0u8; 32];
    shared_key.copy_from_slice(&key_vec);

    let key_ref = peer_vault_key_ref(&req.sender_device_id);
    vault
        .seal(&key_ref, LAN_PEER_KEY_KIND, &inner.shared_key_b64)
        .map_err(|_| (500, "保存配对密钥失败".to_owned()))?;

    let inferred_last_addr = remote_ip.and_then(|ip| match ip {
        IpAddr::V4(v4) if is_usable_lan_ipv4(v4) => {
            let port = req.sender_listen_port.unwrap_or(DEFAULT_LAN_PORT);
            Some(format!("{v4}:{port}"))
        }
        _ => None,
    });

    let peer = PairedPeerSummary {
        device_id: req.sender_device_id,
        device_name: req.sender_device_name,
        os: req.sender_os,
        last_addr: inferred_last_addr,
        sync_providers: true,
        sync_secret_notes: true,
        sync_codex_oauth: false,
        role: "follower".to_owned(),
        last_seen_at: Some(Utc::now().to_rfc3339()),
    };
    db.upsert_paired_peer(&peer, &key_ref)
        .map_err(|_| (500, "写入配对设备失败".to_owned()))?;

    let (ack_nonce, ack_cipher) = encrypt_with_key(&shared_key, b"switchyard-pair-ok")
        .map_err(|_| (500, "生成配对确认失败".to_owned()))?;
    let reply = PairResponseBody {
        device_id: local_device_id.to_owned(),
        device_name: local_device_name(),
        os: std::env::consts::OS.to_owned(),
        nonce_b64: ack_nonce,
        ciphertext_b64: ack_cipher,
    };
    serde_json::to_string(&reply).map_err(|_| (500, "序列化响应失败".to_owned()))
}

/// Server-side handler for `/sync`: authenticates peer via E2E AES-256-GCM key,
/// merges inbound bundle, and responds with encrypted outbound bundle.
pub fn handle_server_sync(
    local_device_id: &str,
    db: &Database,
    vault: &LocalVault,
    body_json: &str,
) -> Result<String, (u16, String)> {
    let packet: EncryptedSyncPacket =
        serde_json::from_str(body_json).map_err(|_| (400, "同步请求格式无效".to_owned()))?;
    let peer = db
        .get_paired_peer(&packet.sender_device_id)
        .map_err(|_| (403, "未配对的设备".to_owned()))?;

    let key_ref = peer_vault_key_ref(&peer.device_id);
    let key_b64 = vault
        .unseal::<String>(&key_ref, LAN_PEER_KEY_KIND)
        .map_err(|_| (500, "读取设备密钥失败".to_owned()))?
        .ok_or_else(|| (403, "设备密钥不存在".to_owned()))?;
    let key_vec = B64
        .decode(&key_b64)
        .map_err(|_| (500, "设备密钥损坏".to_owned()))?;
    if key_vec.len() != 32 {
        return Err((500, "设备密钥长度无效".to_owned()));
    }
    let mut shared_key = [0u8; 32];
    shared_key.copy_from_slice(&key_vec);

    let plain = decrypt_with_key(&shared_key, &packet.nonce_b64, &packet.ciphertext_b64)
        .map_err(|_| (401, "同步数据包验签失败".to_owned()))?;
    let inbound: LanSyncBundle =
        serde_json::from_slice(&plain).map_err(|_| (400, "同步载荷解析失败".to_owned()))?;

    let _ = apply_sync_bundle(db, vault, &peer, inbound);
    let _ = db.touch_paired_peer_seen(&peer.device_id);

    let outbound = export_sync_bundle(db, vault, &peer)
        .map_err(|_| (500, "导出同步数据失败".to_owned()))?;
    let out_bytes = serde_json::to_vec(&outbound).map_err(|_| (500, "序列化失败".to_owned()))?;
    let (nonce_b64, ciphertext_b64) =
        encrypt_with_key(&shared_key, &out_bytes).map_err(|_| (500, "加密响应失败".to_owned()))?;

    let reply = EncryptedSyncPacket {
        sender_device_id: local_device_id.to_owned(),
        nonce_b64,
        ciphertext_b64,
    };
    serde_json::to_string(&reply).map_err(|_| (500, "序列化响应失败".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_e2e_pairing_and_tiered_sync_should_encrypt_and_exclude_antigravity_session() {
        let dir_a = tempfile::tempdir().unwrap();
        let db_a = Database::open(&dir_a.path().join("a.sqlite")).unwrap();
        let vault_a = LocalVault::open(dir_a.path(), false).unwrap();

        let dir_b = tempfile::tempdir().unwrap();
        let db_b = Database::open(&dir_b.path().join("b.sqlite")).unwrap();
        let vault_b = LocalVault::open(dir_b.path(), false).unwrap();

        // Populate A with a provider + an Antigravity account with password/2FA
        let prv_ref = "prv_key_demo";
        vault_a.seal(prv_ref, "provider_api_key", &"sk-lan-secret").unwrap();
        db_a.create_provider(
            &CreateProviderRequest {
                name: "LAN Relay".to_owned(),
                protocol: "openai".to_owned(),
                wire_api: "responses".to_owned(),
                base_url: "https://lan.example.test/v1".to_owned(),
                api_key: None,
                models: None,
                model_configs: None,
            },
            Some(prv_ref),
        )
        .unwrap();

        let acc = db_a
            .create_account(&CreateAccountRequest {
                platform: PlatformKind::AntigravityDesktop,
                email: "agy@example.test".to_owned(),
                display_name: None,
                plan_type: Some("AI Pro".to_owned()),
                note: Some("桌面号".to_owned()),
            })
            .unwrap();
        let (_, secret_ref) = db_a.get_account_note_meta(&acc.id).unwrap();
        vault_a
            .seal(
                &secret_ref,
                "account_secret_note",
                &AccountSecretNote {
                    account_password: Some("Pass123!".to_owned()),
                    two_factor_secret: Some("JBSWY3DPEHPK3PXP".to_owned()),
                    ..AccountSecretNote::default()
                },
            )
            .unwrap();
        db_a.update_account_note_summary(&acc.id, Some("桌面号"), &secret_ref, true, true, true)
            .unwrap();

        let peer = PairedPeerSummary {
            device_id: "peer-b".to_owned(),
            device_name: "MacBook-B".to_owned(),
            os: "macos".to_owned(),
            last_addr: None,
            sync_providers: true,
            sync_secret_notes: true,
            sync_codex_oauth: false,
            role: "follower".to_owned(),
            last_seen_at: None,
        };

        let bundle = export_sync_bundle(&db_a, &vault_a, &peer).unwrap();
        assert_eq!(bundle.providers.len(), 1);
        assert_eq!(bundle.accounts.len(), 1);
        assert!(bundle.accounts[0].codex_oauth.is_none());

        let report = apply_sync_bundle(&db_b, &vault_b, &peer, bundle).unwrap();
        assert_eq!(report.imported_providers, 1);
        assert_eq!(report.imported_accounts, 1);
        assert_eq!(report.updated_notes, 1);

        let b_accounts = db_b.list_accounts().unwrap();
        assert!(b_accounts[0].has_password);
        assert!(b_accounts[0].has_2fa);
    }

    #[test]
    fn rank_lan_interfaces_should_exclude_clash_tun_and_prefer_physical_lan() {
        let ranked = rank_lan_interfaces(vec![
            RawLanInterface {
                ip: Ipv4Addr::new(198, 18, 0, 1),
                interface_name: "utun4".to_owned(),
                description: "Mihomo TUN".to_owned(),
                is_point_to_point: true,
                is_virtual_type: true,
                is_physical_type: false,
                has_gateway: true,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(172, 24, 160, 1),
                interface_name: "vEthernet (WSL)".to_owned(),
                description: "Hyper-V Virtual Ethernet Adapter".to_owned(),
                is_point_to_point: false,
                is_virtual_type: false,
                is_physical_type: true,
                has_gateway: false,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(100, 92, 10, 5),
                interface_name: "utun5".to_owned(),
                description: "Tailscale".to_owned(),
                is_point_to_point: true,
                is_virtual_type: true,
                is_physical_type: false,
                has_gateway: false,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(192, 168, 31, 88),
                interface_name: "WLAN".to_owned(),
                description: "Intel(R) Wi-Fi 6E AX211".to_owned(),
                is_point_to_point: false,
                is_virtual_type: false,
                is_physical_type: true,
                has_gateway: true,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(169, 254, 10, 2),
                interface_name: "en3".to_owned(),
                description: String::new(),
                is_point_to_point: false,
                is_virtual_type: false,
                is_physical_type: true,
                has_gateway: false,
            },
        ]);

        assert!(ranked.iter().all(|c| c.address != "198.18.0.1"));
        assert!(ranked.iter().all(|c| c.address != "169.254.10.2"));
        assert_eq!(ranked[0].address, "192.168.31.88");
        assert!(!ranked[0].is_virtual);
        assert!(ranked.iter().any(|c| c.address == "100.92.10.5" && c.is_virtual));
    }

    #[test]
    fn normalize_peer_addr_should_append_default_port_and_reject_tun_ip() {
        assert_eq!(
            normalize_peer_addr("192.168.1.10").unwrap(),
            "192.168.1.10:38420"
        );
        assert_eq!(
            normalize_peer_addr("http://192.168.1.10：38420/").unwrap(),
            "192.168.1.10:38420"
        );
        assert!(normalize_peer_addr("198.18.0.1:38420").is_err());
        assert!(normalize_peer_addr("198.19.12.3").is_err());
    }

    #[test]
    fn detect_lan_ipv4_should_never_return_tun_fake_ip() {
        let detected = detect_lan_ipv4();
        let candidates = detect_lan_ipv4_candidates();
        assert!(!detected.starts_with("198.18."));
        assert!(!detected.starts_with("198.19."));
        assert!(candidates
            .iter()
            .all(|c| !c.address.starts_with("198.18.") && !c.address.starts_with("198.19.")));
    }
}
