//! Non-blocking, single-flight detection and one-click installer for the official
//! Google Antigravity CLI (`agy`), modeled after verified manifest + SHA-512 workflows.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::adapters::antigravity::quota::find_agy_cli;
use crate::error::{AppError, AppResult};

const MANIFEST_BASE_URL: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
const ALLOWED_HOSTS: [&str; 2] = [
    "antigravity-cli-auto-updater-974169037036.us-central1.run.app",
    "storage.googleapis.com",
];
pub const OFFICIAL_GUIDE_URL: &str = "https://antigravity.google/download#antigravity-cli";
pub const AGY_CLI_INSTALL_EVENT: &str = "switchyard://agy-cli-install-status";

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(25);
const INSTALL_DEADLINE: Duration = Duration::from_secs(180);
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;
const PROGRESS_STEP_BYTES: u64 = 64 * 1024;
const MISSING_CACHE_TTL: Duration = Duration::from_secs(2);
const PUBLISH_RENAME_ATTEMPTS: u32 = 10;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyCliStatus {
    pub supported: bool,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub default_install_path: Option<String>,
    pub install_command: String,
    pub guide_url: String,
    /// "idle" | "checking" | "downloading" | "verifying" | "installing" | "installed" | "cancelled" | "failed"
    pub phase: String,
    pub target_version: Option<String>,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ReleaseManifest {
    version: String,
    url: String,
    sha512: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BinaryFingerprint {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone)]
struct CachedProbe {
    checked_at: Instant,
    fingerprint: Option<BinaryFingerprint>,
    installed: bool,
    version: Option<String>,
}

#[derive(Clone)]
struct InstallControl {
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    job_id: String,
    app: AppHandle,
}

#[derive(Clone)]
struct InstallJob {
    status: AgyCliStatus,
    control: InstallControl,
}

static ACTIVE_JOB: Mutex<Option<InstallJob>> = Mutex::new(None);
static PROBE_CACHE: Mutex<Option<CachedProbe>> = Mutex::new(None);

impl InstallControl {
    fn new(job_id: String, app: AppHandle) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + INSTALL_DEADLINE,
            job_id,
            app,
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err("已取消安装官方 agy CLI".to_owned());
        }
        if Instant::now() >= self.deadline {
            return Err("安装官方 agy CLI 超时，请检查网络连接后重试".to_owned());
        }
        Ok(())
    }

    fn update_and_emit(&self, mutate: impl FnOnce(&mut AgyCliStatus)) {
        let snapshot = if let Ok(mut guard) = ACTIVE_JOB.lock() {
            if let Some(job) = guard
                .as_mut()
                .filter(|j| j.control.job_id == self.job_id)
            {
                mutate(&mut job.status);
                Some(job.status.clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(st) = snapshot {
            let _ = self.app.emit(AGY_CLI_INSTALL_EVENT, st);
        }
    }
}

pub fn is_busy_phase(phase: &str) -> bool {
    matches!(phase, "checking" | "downloading" | "verifying" | "installing")
}

pub fn default_install_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(dirs::data_local_dir)
            .map(|dir| dir.join("agy").join("bin").join("agy.exe"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        dirs::home_dir().map(|dir| dir.join(".local").join("bin").join("agy"))
    }
}

pub fn official_install_command() -> &'static str {
    if cfg!(target_os = "windows") {
        "irm https://antigravity.google/cli/install.ps1 | iex"
    } else {
        "curl -fsSL https://antigravity.google/cli/install.sh | bash"
    }
}

fn is_musl_linux() -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/lib/libc.musl-x86_64.so.1").exists()
            || Path::new("/lib/libc.musl-aarch64.so.1").exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub fn platform_manifest_slug() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("darwin_arm64"),
        ("macos", "x86_64") => Some("darwin_amd64"),
        ("windows", "x86_64") => Some("windows_amd64"),
        ("windows", "aarch64") => Some("windows_arm64"),
        ("linux", "aarch64") => Some(if is_musl_linux() {
            "linux_arm64_musl"
        } else {
            "linux_arm64"
        }),
        ("linux", "x86_64") => Some(if is_musl_linux() {
            "linux_amd64_musl"
        } else {
            "linux_amd64"
        }),
        _ => None,
    }
}

fn binary_fingerprint(path: &Path) -> Option<BinaryFingerprint> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(BinaryFingerprint {
        path: path.to_path_buf(),
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

pub fn invalidate_probe_cache() {
    if let Ok(mut guard) = PROBE_CACHE.lock() {
        *guard = None;
    }
}

/// Extracts a normalized `major.minor.patch` version string from `agy --version` output.
pub fn parse_agy_version(raw: &str) -> Option<(String, (u32, u32, u32))> {
    for token in raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']')) {
        let trimmed = token.trim().trim_start_matches(['v', 'V']);
        let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
        let mut parts = core.split('.');
        let Ok(major) = parts.next().unwrap_or("").parse::<u32>() else {
            continue;
        };
        let Ok(minor) = parts.next().unwrap_or("").parse::<u32>() else {
            continue;
        };
        let Ok(patch) = parts.next().unwrap_or("0").parse::<u32>() else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        return Some((format!("{major}.{minor}.{patch}"), (major, minor, patch)));
    }
    None
}

pub(crate) async fn probe_binary_version(binary: &Path) -> Result<(String, (u32, u32, u32)), String> {
    let bin = binary.to_path_buf();
    let temp_home = tokio::task::spawn_blocking(|| {
        tempfile::Builder::new()
            .prefix("switchyard-agy-ver-")
            .tempdir()
    })
    .await
    .map_err(|_| "创建版本探测目录失败".to_owned())?
    .map_err(|e| format!("创建版本探测目录失败: {e}"))?;

    let mut cmd = Command::new(&bin);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.arg("--version")
        .current_dir(temp_home.path())
        .env("HOME", temp_home.path())
        .env("USERPROFILE", temp_home.path())
        .env("TMPDIR", temp_home.path())
        .env("TMP", temp_home.path())
        .env("TEMP", temp_home.path())
        .env("AGY_CLI_NONINTERACTIVE_HEADLESS", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法执行 agy CLI: {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法读取 agy 标准输出".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "无法读取 agy 错误输出".to_owned())?;

    async fn read_capped(mut pipe: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        (&mut pipe).take(16 * 1024).read_to_end(&mut buf).await?;
        Ok(buf)
    }

    let (status, out_bytes, err_bytes) = tokio::time::timeout(VERSION_PROBE_TIMEOUT, async {
        tokio::try_join!(child.wait(), read_capped(stdout), read_capped(stderr))
    })
    .await
    .map_err(|_| "探测 agy CLI 版本超时".to_owned())?
    .map_err(|e| format!("读取 agy 版本输出失败: {e}"))?;

    if !status.success() {
        return Err("agy --version 执行失败".to_owned());
    }

    let out_str = String::from_utf8_lossy(&out_bytes);
    let err_str = String::from_utf8_lossy(&err_bytes);
    parse_agy_version(&out_str)
        .or_else(|| parse_agy_version(&err_str))
        .ok_or_else(|| "无法解析 agy CLI 版本号".to_owned())
}

async fn inspect_local_cli(force: bool) -> (Option<PathBuf>, bool, Option<String>) {
    let (resolved, fingerprint) = tokio::task::spawn_blocking(|| {
        let path = find_agy_cli();
        let fp = path.as_deref().and_then(binary_fingerprint);
        (path, fp)
    })
    .await
    .unwrap_or((None, None));

    if !force {
        if let Ok(guard) = PROBE_CACHE.lock() {
            if let Some(cached) = guard.as_ref() {
                let fresh_missing =
                    fingerprint.is_none() && cached.checked_at.elapsed() < MISSING_CACHE_TTL;
                let same_bin = fingerprint.is_some() && cached.fingerprint == fingerprint;
                if fresh_missing || same_bin {
                    return (resolved, cached.installed, cached.version.clone());
                }
            }
        }
    }

    let (installed, version) = match resolved.as_deref() {
        None => (false, None),
        Some(path) => match probe_binary_version(path).await {
            Ok((ver, _)) => (true, Some(ver)),
            Err(_) => (true, None),
        },
    };

    if let Ok(mut guard) = PROBE_CACHE.lock() {
        *guard = Some(CachedProbe {
            checked_at: Instant::now(),
            fingerprint,
            installed,
            version: version.clone(),
        });
    }

    (resolved, installed, version)
}

fn build_base_status(
    resolved: Option<PathBuf>,
    installed: bool,
    version: Option<String>,
) -> AgyCliStatus {
    AgyCliStatus {
        supported: platform_manifest_slug().is_some() && default_install_path().is_some(),
        installed,
        path: resolved.map(|p| p.display().to_string()),
        version,
        default_install_path: default_install_path().map(|p| p.display().to_string()),
        install_command: official_install_command().to_owned(),
        guide_url: OFFICIAL_GUIDE_URL.to_owned(),
        phase: if installed {
            "installed".to_owned()
        } else {
            "idle".to_owned()
        },
        target_version: None,
        received_bytes: 0,
        total_bytes: None,
        percent: None,
        error: None,
    }
}

pub async fn get_status(force: bool) -> AgyCliStatus {
    if let Ok(guard) = ACTIVE_JOB.lock() {
        if let Some(job) = guard.as_ref() {
            if is_busy_phase(&job.status.phase) {
                return job.status.clone();
            }
        }
    }

    let (resolved, installed, version) = inspect_local_cli(force).await;
    let mut base = build_base_status(resolved, installed, version);

    if let Ok(guard) = ACTIVE_JOB.lock() {
        if let Some(job) = guard.as_ref() {
            if is_busy_phase(&job.status.phase) {
                return job.status.clone();
            }
            if !base.installed && matches!(job.status.phase.as_str(), "failed" | "cancelled") {
                base.phase = job.status.phase.clone();
                base.error = job.status.error.clone();
                base.target_version = job.status.target_version.clone();
            }
        }
    }
    base
}

pub async fn cancel_install(app: &AppHandle) -> AgyCliStatus {
    let active = ACTIVE_JOB
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .as_ref()
                .filter(|j| is_busy_phase(&j.status.phase))
                .cloned()
        });
    if let Some(job) = active {
        job.control.cancel();
        job.control.update_and_emit(|st| {
            st.phase = "cancelled".to_owned();
            st.error = Some("已取消安装官方 agy CLI".to_owned());
        });
    }
    let st = get_status(false).await;
    let _ = app.emit(AGY_CLI_INSTALL_EVENT, st.clone());
    st
}

pub async fn start_install(app: AppHandle) -> AppResult<AgyCliStatus> {
    let Some(slug) = platform_manifest_slug() else {
        return Err(AppError::InvalidInput(
            "当前系统架构暂不支持应用内自动安装 agy CLI，请使用官方命令行安装".to_owned(),
        ));
    };
    let Some(target_path) = default_install_path() else {
        return Err(AppError::InvalidInput(
            "无法确定本机 agy CLI 安装目录".to_owned(),
        ));
    };

    let mut initial = get_status(true).await;
    if is_busy_phase(&initial.phase) || initial.installed {
        return Ok(initial);
    }

    let job_id = uuid::Uuid::new_v4().to_string();
    let control = InstallControl::new(job_id, app.clone());
    initial.phase = "checking".to_owned();
    initial.target_version = None;
    initial.received_bytes = 0;
    initial.total_bytes = None;
    initial.percent = Some(0);
    initial.error = None;

    {
        let mut guard = ACTIVE_JOB
            .lock()
            .map_err(|_| AppError::InvalidInput("安装状态锁异常".to_owned()))?;
        if let Some(existing) = guard.as_ref() {
            if is_busy_phase(&existing.status.phase) {
                return Ok(existing.status.clone());
            }
        }
        *guard = Some(InstallJob {
            status: initial.clone(),
            control: control.clone(),
        });
    }

    let _ = app.emit(AGY_CLI_INSTALL_EVENT, initial.clone());

    tokio::spawn(async move {
        let result = run_install_pipeline(slug, &target_path, &control).await;
        match result {
            Ok((ver, path)) => {
                control.update_and_emit(|st| {
                    st.installed = true;
                    st.path = Some(path.display().to_string());
                    st.version = Some(ver.clone());
                    st.target_version = Some(ver);
                    st.phase = "installed".to_owned();
                    st.percent = Some(100);
                    st.error = None;
                });
            }
            Err(err_msg) => {
                let was_cancelled = control.cancelled.load(Ordering::SeqCst);
                control.update_and_emit(|st| {
                    st.phase = if was_cancelled {
                        "cancelled".to_owned()
                    } else {
                        "failed".to_owned()
                    };
                    st.error = Some(err_msg);
                });
            }
        }
    });

    Ok(initial)
}

fn validate_official_https_url(raw: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|_| "官方 CLI 清单中的下载地址格式无效".to_owned())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("拒绝非 HTTPS 或包含凭据的下载地址".to_owned());
    }
    let Some(host) = parsed.host_str() else {
        return Err("下载地址缺少主机名".to_owned());
    };
    if !ALLOWED_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return Err(format!("拒绝非官方域名下载: {host}"));
    }
    Ok(parsed)
}

fn validate_manifest(manifest: &ReleaseManifest) -> Result<(String, reqwest::Url, String), String> {
    let (normalized_ver, _) = parse_agy_version(&manifest.version)
        .ok_or_else(|| "官方 CLI 清单版本号无效".to_owned())?;
    let sha512 = manifest.sha512.trim().to_ascii_lowercase();
    if sha512.len() != 128 || !sha512.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("官方 CLI 清单 SHA-512 校验值格式无效".to_owned());
    }
    let url = validate_official_https_url(&manifest.url)?;
    Ok((normalized_ver, url, sha512))
}

fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let host_ok = attempt.url().scheme() == "https"
                && attempt
                    .url()
                    .host_str()
                    .is_some_and(|h| ALLOWED_HOSTS.iter().any(|a| h.eq_ignore_ascii_case(a)));
            if !host_ok {
                attempt.error("untrusted redirect host")
            } else if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|e| format!("初始化下载客户端失败: {e}"))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

async fn run_install_pipeline(
    slug: &'static str,
    target_path: &Path,
    control: &InstallControl,
) -> Result<(String, PathBuf), String> {
    control.check()?;
    let client = build_http_client()?;

    // 1. Fetch and validate official release manifest
    let manifest_url = validate_official_https_url(&format!("{MANIFEST_BASE_URL}/{slug}.json"))?;
    let resp = tokio::time::timeout(MANIFEST_TIMEOUT, client.get(manifest_url).send())
        .await
        .map_err(|_| "获取官方 agy CLI 清单超时，请检查代理或网络".to_owned())?
        .map_err(|e| format!("获取官方 agy CLI 清单失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("获取官方 agy CLI 清单失败 (HTTP {})", resp.status().as_u16()));
    }
    let manifest_bytes = tokio::time::timeout(MANIFEST_TIMEOUT, resp.bytes())
        .await
        .map_err(|_| "读取官方 agy CLI 清单超时".to_owned())?
        .map_err(|e| format!("读取官方 agy CLI 清单失败: {e}"))?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err("官方清单大小异常".to_owned());
    }
    let manifest: ReleaseManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| "解析官方 agy CLI 清单失败".to_owned())?;
    let (manifest_version, download_url, expected_sha512) = validate_manifest(&manifest)?;

    control.update_and_emit(|st| {
        st.target_version = Some(manifest_version.clone());
    });

    // 2. Stream download & compute SHA-512
    control.check()?;
    let dl_resp = tokio::time::timeout(MANIFEST_TIMEOUT, client.get(download_url.clone()).send())
        .await
        .map_err(|_| "连接官方 CLI 下载服务器超时，请检查网络".to_owned())?
        .map_err(|e| format!("下载官方 agy CLI 失败: {e}"))?;
    if !dl_resp.status().is_success() {
        return Err(format!(
            "下载官方 agy CLI 失败 (HTTP {})",
            dl_resp.status().as_u16()
        ));
    }
    let total_bytes = dl_resp.content_length().filter(|&n| n > 0);
    if let Some(total) = total_bytes {
        if total > MAX_BINARY_BYTES {
            return Err("安装包体积超出安全限制".to_owned());
        }
    }

    let temp_dir = tokio::task::spawn_blocking(|| {
        tempfile::Builder::new()
            .prefix("switchyard-agy-install-")
            .tempdir()
    })
    .await
    .map_err(|_| "创建临时下载目录失败".to_owned())?
    .map_err(|e| format!("创建临时下载目录失败: {e}"))?;

    let is_tar_gz = download_url.path().to_ascii_lowercase().ends_with(".tar.gz");
    let payload_path = temp_dir.path().join(if is_tar_gz {
        "agy.tar.gz"
    } else {
        "agy.bin"
    });

    control.update_and_emit(|st| {
        st.phase = "downloading".to_owned();
        st.received_bytes = 0;
        st.total_bytes = total_bytes;
        st.percent = total_bytes.map(|_| 0);
    });

    let mut out_file =
        File::create(&payload_path).map_err(|e| format!("创建临时安装包文件失败: {e}"))?;
    let mut stream = dl_resp.bytes_stream();
    let mut hasher = Sha512::new();
    let mut received: u64 = 0;
    let mut last_reported: u64 = 0;

    while let Some(chunk_res) = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, stream.next())
        .await
        .map_err(|_| "下载 agy CLI 中断或超时，请重试".to_owned())?
    {
        control.check()?;
        let chunk = chunk_res.map_err(|e| format!("下载 agy CLI 流中断: {e}"))?;
        received = received.saturating_add(chunk.len() as u64);
        if received > MAX_BINARY_BYTES {
            return Err("下载文件体积超出安全限制".to_owned());
        }
        hasher.update(&chunk);
        out_file
            .write_all(&chunk)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;

        if received.saturating_sub(last_reported) >= PROGRESS_STEP_BYTES {
            last_reported = received;
            let pct = total_bytes.and_then(|tot| {
                received
                    .saturating_mul(100)
                    .checked_div(tot)
                    .map(|v| v.min(100) as u8)
            });
            control.update_and_emit(|st| {
                st.received_bytes = received;
                st.percent = pct;
            });
        }
    }
    out_file
        .flush()
        .map_err(|e| format!("刷新临时文件失败: {e}"))?;
    let _ = out_file.sync_all();
    drop(out_file);

    // 3. Verify SHA-512 integrity
    control.check()?;
    control.update_and_emit(|st| {
        st.received_bytes = received;
        st.percent = Some(100);
        st.phase = "verifying".to_owned();
    });

    let actual_sha512 = hex_encode(&hasher.finalize());
    if actual_sha512 != expected_sha512 {
        return Err("安装包 SHA-512 校验不匹配，已中止安装".to_owned());
    }

    // 4. Extract / stage & verify binary before atomic publish
    control.check()?;
    control.update_and_emit(|st| {
        st.phase = "installing".to_owned();
    });

    let target_dir = target_path
        .parent()
        .ok_or_else(|| "安装目标目录无效".to_owned())?
        .to_path_buf();
    let sibling_temp = target_dir.join(format!(
        ".agy.switchyard-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    let payload_clone = payload_path.clone();
    let extract_root = temp_dir.path().join("extracted");
    let sibling_clone = sibling_temp.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        fs::create_dir_all(&target_dir)
            .map_err(|e| format!("创建安装目录 {} 失败: {e}", target_dir.display()))?;
        let stage_res = (|| {
            if is_tar_gz {
                extract_binary_from_tar_gz(&payload_clone, &extract_root, &sibling_clone)?;
            } else {
                fs::copy(&payload_clone, &sibling_clone)
                    .map_err(|e| format!("复制 agy 二进制失败: {e}"))?;
            }
            prepare_executable_permissions(&sibling_clone)?;
            Ok(())
        })();
        if stage_res.is_err() {
            let _ = fs::remove_file(&sibling_clone);
        }
        stage_res
    })
    .await
    .map_err(|_| "安装阶段线程异常".to_owned())??;

    // Verify the staged binary runs cleanly before publishing it into place
    let verified_version = match probe_binary_version(&sibling_temp).await {
        Ok((ver, _)) => ver,
        Err(err) => {
            let _ = fs::remove_file(&sibling_temp);
            return Err(format!("已下载的 agy CLI 校验启动失败: {err}"));
        }
    };

    if let Err(err) = control.check() {
        let _ = fs::remove_file(&sibling_temp);
        return Err(err);
    }

    let sibling_pub = sibling_temp.clone();
    let target_pub = target_path.to_path_buf();
    tokio::task::spawn_blocking(move || atomic_publish_binary(&sibling_pub, &target_pub))
        .await
        .map_err(|_| "发布二进制线程异常".to_owned())??;

    invalidate_probe_cache();
    Ok((verified_version, target_path.to_path_buf()))
}

fn tar_executable() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "/usr/bin/tar"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "tar"
    }
}

fn validate_tar_listing(listing: &str) -> Result<(), String> {
    for raw_line in listing.lines() {
        let entry = raw_line.trim();
        if entry.is_empty() {
            continue;
        }
        if entry.starts_with('/') || entry.starts_with('\\') {
            return Err("压缩包包含非法绝对路径".to_owned());
        }
        if entry
            .split(['/', '\\'])
            .any(|seg| seg == "..")
        {
            return Err("压缩包包含非法路径穿越".to_owned());
        }
    }
    Ok(())
}

fn find_extracted_cli_binary(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if matches!(name, "antigravity" | "agy" | "agy.exe") {
                    return Some(path);
                }
            }
        } else if meta.is_dir() {
            if let Some(found) = find_extracted_cli_binary(&path) {
                return Some(found);
            }
        }
    }
    None
}

fn extract_binary_from_tar_gz(
    archive_path: &Path,
    extract_dir: &Path,
    staged_binary_path: &Path,
) -> Result<(), String> {
    // Inspect entries first to reject path traversal before extraction.
    let mut list_cmd = std::process::Command::new(tar_executable());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        list_cmd.creation_flags(0x0800_0000);
    }
    let list_out = list_cmd
        .args(["-tzf"])
        .arg(archive_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("检查安装包结构失败: {e}"))?;
    if !list_out.status.success() {
        return Err("官方 agy 安装包损坏或格式无效".to_owned());
    }
    validate_tar_listing(&String::from_utf8_lossy(&list_out.stdout))?;

    fs::create_dir_all(extract_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;
    let mut extract_cmd = std::process::Command::new(tar_executable());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        extract_cmd.creation_flags(0x0800_0000);
    }
    let status = extract_cmd
        .args(["-xzf"])
        .arg(archive_path)
        .arg("-C")
        .arg(extract_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("解压官方 agy 安装包失败: {e}"))?;
    if !status.success() {
        return Err("解压官方 agy 安装包失败".to_owned());
    }

    let found = find_extracted_cli_binary(extract_dir)
        .ok_or_else(|| "安装包内未找到 agy 可执行文件".to_owned())?;
    let size = fs::metadata(&found).map(|m| m.len()).unwrap_or(0);
    if size == 0 || size > MAX_BINARY_BYTES {
        return Err("解压后的 agy 可执行文件体积异常".to_owned());
    }
    fs::copy(&found, staged_binary_path).map_err(|e| format!("写入 agy 可执行文件失败: {e}"))?;
    Ok(())
}

fn prepare_executable_permissions(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("设置 agy 可执行权限失败: {e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("xattr")
            .args(["-d", "com.apple.quarantine"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn atomic_publish_binary(staged_sibling: &Path, target_path: &Path) -> Result<(), String> {
    let mut delay = Duration::from_millis(50);
    for attempt in 1..=PUBLISH_RENAME_ATTEMPTS {
        match fs::rename(staged_sibling, target_path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                // On Windows, `rename` fails if destination exists and is momentarily locked;
                // remove existing target on retry if needed, or retry with backoff.
                #[cfg(target_os = "windows")]
                if target_path.exists() {
                    let _ = fs::remove_file(target_path);
                    if fs::rename(staged_sibling, target_path).is_ok() {
                        return Ok(());
                    }
                }
                if attempt == PUBLISH_RENAME_ATTEMPTS {
                    let _ = fs::remove_file(staged_sibling);
                    return Err(format!(
                        "写入目标路径 {} 失败: {err}",
                        target_path.display()
                    ));
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(400));
            }
        }
    }
    Err("写入 agy CLI 目标路径失败".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_version_should_extract_semver_from_various_outputs() {
        assert_eq!(
            parse_agy_version("agy version v1.6.4 (build 4620)").map(|v| v.0),
            Some("1.6.4".to_owned())
        );
        assert_eq!(
            parse_agy_version("1.5.24\n").map(|v| v.0),
            Some("1.5.24".to_owned())
        );
        assert!(parse_agy_version("unknown output").is_none());
    }

    #[test]
    fn validate_manifest_should_enforce_official_https_and_sha512() {
        let valid = ReleaseManifest {
            version: "1.6.4".to_owned(),
            url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.4/cli.tar.gz"
                .to_owned(),
            sha512: "a".repeat(128),
        };
        assert!(validate_manifest(&valid).is_ok());

        let bad_host = ReleaseManifest {
            url: "https://evil.example.com/agy.tar.gz".to_owned(),
            ..valid.clone()
        };
        assert!(validate_manifest(&bad_host).is_err());

        let bad_scheme = ReleaseManifest {
            url: "http://storage.googleapis.com/agy.tar.gz".to_owned(),
            ..valid.clone()
        };
        assert!(validate_manifest(&bad_scheme).is_err());

        let bad_hash = ReleaseManifest {
            sha512: "not-a-sha512".to_owned(),
            ..valid
        };
        assert!(validate_manifest(&bad_hash).is_err());
    }

    #[test]
    fn validate_tar_listing_should_reject_traversal_and_absolute_paths() {
        assert!(validate_tar_listing("antigravity\nREADME.md\n").is_ok());
        assert!(validate_tar_listing("../etc/passwd\n").is_err());
        assert!(validate_tar_listing("/usr/local/bin/agy\n").is_err());
    }
}
