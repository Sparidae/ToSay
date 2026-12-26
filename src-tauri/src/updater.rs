use crate::ipc::{self, IpcRequest};
use crate::models::{
    sanitize_error_message, PendingUpdateInfo, RemoteReleaseInfo, UpdateCheckResult,
    UpdateDownloadProgress, APP_VERSION,
};
use crate::storage::{self, Storage};
use chrono::Local;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const GITHUB_REPO_URL: &str = "https://github.com/Sparidae/ToSay";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/Sparidae/ToSay/releases";
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Sparidae/ToSay/releases/latest";

const MAX_INSTALLER_DOWNLOAD_BYTES: u64 = 200 * 1024 * 1024;
const PROGRESS_EMIT_STEP_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingUpdateMeta {
    version: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    staged_at: String,
    #[serde(default)]
    installer_filename: Option<String>,
}

/// Resolves the local update staging directory:
/// 1. `TOSAY_UPDATE_DIR` override (for isolated QA / unit tests).
/// 2. `%LOCALAPPDATA%\ToSay\pending-update\`.
pub fn pending_update_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("TOSAY_UPDATE_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local_appdata)
            .join("ToSay")
            .join("pending-update");
    }

    if let Some(base) = directories::BaseDirs::new() {
        return base.data_local_dir().join("ToSay").join("pending-update");
    }

    PathBuf::from("pending-update")
}

/// Pure-Rust semantic version parser (`MAJOR.MINOR.PATCH`, optional leading `v`, optional `-pre`/`+build`).
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim().trim_start_matches(['v', 'V']);
    let core = trimmed
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true iff `candidate` is strictly newer than `current` by semantic version comparison.
pub fn is_version_newer(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(cand), Some(cur)) => cand > cur,
        _ => false,
    }
}

fn is_safe_filename(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

/// Extracts `<version>` from a conventional NSIS installer filename (`ToSay_<ver>_x64-setup.exe`).
pub fn extract_installer_version(filename: &str) -> Option<&str> {
    let trimmed = filename.trim();
    if trimmed.len() <= "ToSay__x64-setup.exe".len() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("tosay_") || !lower.ends_with("_x64-setup.exe") {
        return None;
    }
    let ver = &trimmed["ToSay_".len()..trimmed.len() - "_x64-setup.exe".len()];
    parse_semver(ver)?;
    Some(ver)
}

/// Validates that a remote update URL uses `https://` (or loopback `http://` for local tests).
pub fn is_allowed_download_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    match parsed.scheme() {
        "https" => parsed.host_str().is_some(),
        "http" => matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        _ => false,
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses a `SHA256SUMS.txt` or `.sha256` payload to extract the 64-hex SHA-256 digest for `target_filename`.
pub fn parse_sha256_for_filename(checksums_text: &str, target_filename: &str) -> Option<String> {
    let clean = checksums_text.trim_start_matches('\u{feff}');
    let target_lower = target_filename.trim().to_ascii_lowercase();
    let mut bare_hashes = Vec::new();

    for raw_line in clean.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        if !is_valid_sha256_hex(first) {
            continue;
        }
        if let Some(rest) = parts.next() {
            let candidate = rest.trim_start_matches('*');
            let base = candidate
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(candidate)
                .to_ascii_lowercase();
            if base == target_lower {
                return Some(first.to_ascii_lowercase());
            }
        } else {
            bare_hashes.push(first.to_ascii_lowercase());
        }
    }

    if bare_hashes.len() == 1 {
        return bare_hashes.into_iter().next();
    }
    None
}

#[derive(Debug, Deserialize)]
struct GithubReleaseApiResponse {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Parses GitHub `/releases/latest` JSON and returns `Some(RemoteReleaseInfo)` iff a stable,
/// newer Windows NSIS installer asset exists.
pub fn parse_github_release_json(
    raw_json: &str,
    current_version: &str,
) -> Result<Option<RemoteReleaseInfo>, String> {
    let release: GithubReleaseApiResponse =
        serde_json::from_str(raw_json.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("解析 GitHub Release 信息失败：{e}"))?;

    if release.draft || release.prerelease {
        return Ok(None);
    }

    let version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if parse_semver(&version).is_none() {
        return Err(format!("GitHub Release 标签格式无效：{}", release.tag_name));
    }
    if !is_version_newer(&version, current_version) {
        return Ok(None);
    }

    let expected_name = format!("ToSay_{version}_x64-setup.exe");
    let installer = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&expected_name))
        .or_else(|| {
            release.assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.starts_with("tosay_") && lower.ends_with("_x64-setup.exe")
            })
        })
        .ok_or_else(|| format!("v{version} 尚未附带 Windows x64 安装包"))?;

    if !is_safe_filename(&installer.name) || !is_allowed_download_url(&installer.browser_download_url)
    {
        return Err("远程安装包文件名或下载地址不合法".to_string());
    }

    let expected_sha_asset = format!("{}.sha256", installer.name);
    let sha256_url = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&expected_sha_asset))
        })
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".sha256"))
        })
        .map(|a| a.browser_download_url.clone())
        .filter(|u| is_allowed_download_url(u));

    let html_url = release
        .html_url
        .filter(|u| is_allowed_download_url(u))
        .unwrap_or_else(|| format!("{GITHUB_RELEASES_URL}/tag/{}", release.tag_name.trim()));

    Ok(Some(RemoteReleaseInfo {
        version: version.clone(),
        tag_name: release.tag_name.trim().to_string(),
        name: release
            .name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("ToSay v{version}")),
        notes: release.body.unwrap_or_default().trim().to_string(),
        published_at: release.published_at.unwrap_or_default().trim().to_string(),
        html_url,
        installer_name: installer.name.clone(),
        installer_url: installer.browser_download_url.clone(),
        installer_size: installer.size,
        sha256_url,
        expected_sha256: None,
    }))
}

fn build_update_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("ToSay/{APP_VERSION}"))
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        .build()
        .map_err(|e| format!("初始化网络客户端失败：{}", sanitize_error_message(&e.to_string())))
}

/// Checks local `pending-update` AND queries GitHub Releases API once (ONLY invoked on explicit user action).
pub async fn check_remote_release_update() -> UpdateCheckResult {
    let api_url = std::env::var("TOSAY_GITHUB_RELEASE_API")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| GITHUB_LATEST_RELEASE_API.to_string());
    check_remote_release_update_from(&api_url, &pending_update_dir(), APP_VERSION).await
}

pub async fn check_remote_release_update_from(
    api_url: &str,
    pending_dir: &Path,
    current_version: &str,
) -> UpdateCheckResult {
    let local_pending = check_pending_update_in(pending_dir, current_version);

    if !is_allowed_download_url(api_url) {
        return UpdateCheckResult {
            current_version: current_version.to_string(),
            local_pending,
            remote_release: None,
            remote_error: Some("GitHub Releases 接口地址无效".to_string()),
        };
    }

    let client = match build_update_http_client(Duration::from_secs(18)) {
        Ok(c) => c,
        Err(err) => {
            return UpdateCheckResult {
                current_version: current_version.to_string(),
                local_pending,
                remote_release: None,
                remote_error: Some(err),
            };
        }
    };

    let resp = match client
        .get(api_url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            let msg = if err.is_timeout() {
                "连接 GitHub 超时，请检查网络或代理设置".to_string()
            } else {
                format!(
                    "无法连接 GitHub 检查更新：{}",
                    sanitize_error_message(&err.to_string())
                )
            };
            return UpdateCheckResult {
                current_version: current_version.to_string(),
                local_pending,
                remote_release: None,
                remote_error: Some(msg),
            };
        }
    };

    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return UpdateCheckResult {
            current_version: current_version.to_string(),
            local_pending,
            remote_release: None,
            remote_error: None,
        };
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return UpdateCheckResult {
            current_version: current_version.to_string(),
            local_pending,
            remote_release: None,
            remote_error: Some("GitHub API 请求频率受限，请稍后重试或直接访问 GitHub Releases 页面".to_string()),
        };
    }
    if !status.is_success() {
        return UpdateCheckResult {
            current_version: current_version.to_string(),
            local_pending,
            remote_release: None,
            remote_error: Some(format!("GitHub Releases 返回 HTTP {}", status.as_u16())),
        };
    }

    let body = match resp.text().await {
        Ok(t) => t,
        Err(err) => {
            return UpdateCheckResult {
                current_version: current_version.to_string(),
                local_pending,
                remote_release: None,
                remote_error: Some(format!(
                    "读取 GitHub 更新响应失败：{}",
                    sanitize_error_message(&err.to_string())
                )),
            };
        }
    };

    match parse_github_release_json(&body, current_version) {
        Ok(remote_release) => UpdateCheckResult {
            current_version: current_version.to_string(),
            local_pending,
            remote_release,
            remote_error: None,
        },
        Err(err) => UpdateCheckResult {
            current_version: current_version.to_string(),
            local_pending,
            remote_release: None,
            remote_error: Some(err),
        },
    }
}

/// Downloads a GitHub Release Windows NSIS installer into `pending-update/`, verifies its
/// SHA-256 digest against `SHA256SUMS.txt`, writes `meta.json`, and cleans older installers.
pub async fn download_and_stage_remote_release<F>(
    release: &RemoteReleaseInfo,
    progress_cb: F,
) -> Result<PendingUpdateInfo, String>
where
    F: FnMut(UpdateDownloadProgress),
{
    download_and_stage_remote_release_in(release, &pending_update_dir(), APP_VERSION, progress_cb)
        .await
}

pub async fn download_and_stage_remote_release_in<F>(
    release: &RemoteReleaseInfo,
    pending_dir: &Path,
    current_version: &str,
    mut progress_cb: F,
) -> Result<PendingUpdateInfo, String>
where
    F: FnMut(UpdateDownloadProgress),
{
    let ver = release.version.trim().trim_start_matches(['v', 'V']);
    if !is_version_newer(ver, current_version) {
        return Err(format!("目标版本 v{ver} 不高于当前版本 v{current_version}"));
    }
    if !is_safe_filename(&release.installer_name) {
        return Err("安装包文件名包含非法路径字符".to_string());
    }
    if !is_allowed_download_url(&release.installer_url) {
        return Err("安装包下载地址必须使用 HTTPS".to_string());
    }

    let client = build_update_http_client(Duration::from_secs(300))?;

    // 1. Resolve mandatory SHA-256 expected checksum before installing anything.
    let expected_sha256 = if let Some(h) = release
        .expected_sha256
        .as_deref()
        .map(str::trim)
        .filter(|h| is_valid_sha256_hex(h))
    {
        h.to_ascii_lowercase()
    } else if let Some(sha_url) = release.sha256_url.as_deref() {
        if !is_allowed_download_url(sha_url) {
            return Err("SHA256 校验文件地址必须使用 HTTPS".to_string());
        }
        let sha_resp = client.get(sha_url).send().await.map_err(|e| {
            format!(
                "下载 SHA256 校验文件失败：{}",
                sanitize_error_message(&e.to_string())
            )
        })?;
        if !sha_resp.status().is_success() {
            return Err(format!(
                "获取 SHA256 校验文件失败（HTTP {}）",
                sha_resp.status().as_u16()
            ));
        }
        let sha_text = sha_resp.text().await.map_err(|e| {
            format!(
                "读取 SHA256 校验文件失败：{}",
                sanitize_error_message(&e.to_string())
            )
        })?;
        parse_sha256_for_filename(&sha_text, &release.installer_name).ok_or_else(|| {
            format!(
                "SHA256SUMS.txt 中未找到 {} 的校验摘要，已中止下载",
                release.installer_name
            )
        })?
    } else {
        return Err(
            "该版本未提供 SHA256SUMS.txt 校验文件，为确保安全请前往 GitHub Releases 页面手动核验下载"
                .to_string(),
        );
    };

    // 2. Stream installer into temporary `.part` file while hashing SHA-256 incrementally.
    fs::create_dir_all(pending_dir)
        .map_err(|e| format!("无法创建更新暂存目录：{}", sanitize_error_message(&e.to_string())))?;
    let part_path = pending_dir.join(format!("{}.part", release.installer_name));
    let final_path = pending_dir.join(&release.installer_name);
    let _ = fs::remove_file(&part_path);

    let resp = client
        .get(&release.installer_url)
        .send()
        .await
        .map_err(|e| {
            format!(
                "下载安装包失败：{}",
                sanitize_error_message(&e.to_string())
            )
        })?;
    if !resp.status().is_success() {
        return Err(format!(
            "下载安装包失败（HTTP {}）",
            resp.status().as_u16()
        ));
    }

    let total_bytes = resp
        .content_length()
        .or_else(|| (release.installer_size > 0).then_some(release.installer_size));
    if let Some(total) = total_bytes {
        if total > MAX_INSTALLER_DOWNLOAD_BYTES {
            return Err("远程安装包体积异常超出上限，已中止下载".to_string());
        }
    }

    let mut file = File::create(&part_path)
        .map_err(|e| format!("无法创建临时下载文件：{}", sanitize_error_message(&e.to_string())))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emitted: u64 = 0;

    progress_cb(UpdateDownloadProgress {
        version: ver.to_string(),
        downloaded_bytes: 0,
        total_bytes,
        percent: total_bytes.map(|_| 0),
        stage: "downloading".to_string(),
    });

    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err(format!(
                    "下载过程连接中断：{}",
                    sanitize_error_message(&e.to_string())
                ));
            }
        };
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_INSTALLER_DOWNLOAD_BYTES {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("下载文件大小超过安全上限，已中止".to_string());
        }
        if let Err(e) = file.write_all(&chunk) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "写入安装包失败：{}",
                sanitize_error_message(&e.to_string())
            ));
        }
        hasher.update(&chunk);

        if downloaded.saturating_sub(last_emitted) >= PROGRESS_EMIT_STEP_BYTES {
            last_emitted = downloaded;
            let pct = total_bytes
                .filter(|&t| t > 0)
                .map(|t| ((downloaded.saturating_mul(100)) / t).min(100) as u8);
            progress_cb(UpdateDownloadProgress {
                version: ver.to_string(),
                downloaded_bytes: downloaded,
                total_bytes,
                percent: pct,
                stage: "downloading".to_string(),
            });
        }
    }

    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("刷新安装包磁盘缓存失败：{e}"));
    }
    drop(file);

    // 3. Verify SHA-256 digest before placing the installer.
    progress_cb(UpdateDownloadProgress {
        version: ver.to_string(),
        downloaded_bytes: downloaded,
        total_bytes: total_bytes.or(Some(downloaded)),
        percent: Some(100),
        stage: "verifying".to_string(),
    });

    let actual_sha256: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !actual_sha256.eq_ignore_ascii_case(&expected_sha256) {
        let _ = fs::remove_file(&part_path);
        return Err(
            "安装包 SHA256 校验失败，已自动删除损坏文件，请重试或前往 GitHub 手动下载".to_string(),
        );
    }

    // 4. Atomically stage verified installer + `meta.json` and prune older installers.
    progress_cb(UpdateDownloadProgress {
        version: ver.to_string(),
        downloaded_bytes: downloaded,
        total_bytes: total_bytes.or(Some(downloaded)),
        percent: Some(100),
        stage: "staging".to_string(),
    });

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        format!("无法保存已校验的安装包：{e}")
    })?;

    cleanup_other_installers_in(pending_dir, &release.installer_name);

    let staged_at = Local::now().to_rfc3339();
    let meta = PendingUpdateMeta {
        version: ver.to_string(),
        notes: release.notes.trim().to_string(),
        staged_at: staged_at.clone(),
        installer_filename: Some(release.installer_name.clone()),
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| format!("序列化更新元数据失败：{e}"))?;
    let meta_tmp = pending_dir.join("meta.json.tmp");
    let meta_path = pending_dir.join("meta.json");
    fs::write(&meta_tmp, &meta_bytes).map_err(|e| format!("写入更新元数据失败：{e}"))?;
    if meta_path.exists() {
        let _ = fs::remove_file(&meta_path);
    }
    fs::rename(&meta_tmp, &meta_path).map_err(|e| {
        let _ = fs::remove_file(&meta_tmp);
        format!("保存更新元数据失败：{e}")
    })?;

    Ok(PendingUpdateInfo {
        version: ver.to_string(),
        current_version: current_version.to_string(),
        notes: release.notes.trim().to_string(),
        staged_at,
        staged_exe_path: final_path.to_string_lossy().into_owned(),
        is_installer: true,
    })
}

fn cleanup_other_installers_in(dir: &Path, keep_filename: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case(keep_filename) {
            continue;
        }
        if extract_installer_version(name).is_some() {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Removes all leftover `ToSay_<ver>_x64-setup.exe` installers whose version is `<= current_version`
/// as well as any orphaned `.part` temporary download files.
pub fn cleanup_stale_installers_in(dir: &Path, current_version: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.to_ascii_lowercase().ends_with(".part") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if let Some(ver) = extract_installer_version(name) {
            if !is_version_newer(ver, current_version) {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn resolve_staged_artifact(
    dir: &Path,
    version: &str,
    installer_filename: Option<&str>,
) -> Option<(PathBuf, bool)> {
    if let Some(raw_name) = installer_filename {
        let trimmed = raw_name.trim();
        if !trimmed.is_empty() {
            if !is_safe_filename(trimmed) {
                return None;
            }
            let path = dir.join(trimmed);
            if !path.is_file() {
                return None;
            }
            let is_installer = !trimmed.eq_ignore_ascii_case("ToSay.exe");
            return Some((path, is_installer));
        }
    }

    let conventional_setup = dir.join(format!("ToSay_{version}_x64-setup.exe"));
    if conventional_setup.is_file() {
        return Some((conventional_setup, true));
    }

    let raw_exe = dir.join("ToSay.exe");
    if raw_exe.is_file() {
        return Some((raw_exe, false));
    }

    None
}

/// Checks `%LOCALAPPDATA%\ToSay\pending-update\` (or `TOSAY_UPDATE_DIR`) for a newer staged
/// NSIS setup installer (or backward-compat raw `ToSay.exe`).
/// Returns `Some(PendingUpdateInfo)` ONLY when `meta.json` and the referenced update artifact
/// both exist and `meta.version > APP_VERSION`.
pub fn check_pending_update() -> Option<PendingUpdateInfo> {
    check_pending_update_in(&pending_update_dir(), APP_VERSION)
}

pub fn check_pending_update_in(dir: &Path, current_version: &str) -> Option<PendingUpdateInfo> {
    let meta_path = dir.join("meta.json");
    if !meta_path.is_file() {
        return None;
    }

    let raw = fs::read_to_string(&meta_path).ok()?;
    let raw_clean = raw.trim_start_matches('\u{feff}');
    let meta: PendingUpdateMeta = serde_json::from_str(raw_clean).ok()?;
    let ver = meta
        .version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if !is_version_newer(&ver, current_version) {
        return None;
    }

    let (artifact_path, is_installer) =
        resolve_staged_artifact(dir, &ver, meta.installer_filename.as_deref())?;

    Some(PendingUpdateInfo {
        version: ver,
        current_version: current_version.to_string(),
        notes: meta.notes.trim().to_string(),
        staged_at: meta.staged_at.trim().to_string(),
        staged_exe_path: artifact_path.to_string_lossy().into_owned(),
        is_installer,
    })
}

/// Best-effort cleanup of leftover `.old`, `updater.exe`, and already-applied staged artifacts.
pub fn cleanup_stale_updater_artifacts() {
    if let Ok(cur_exe) = std::env::current_exe() {
        let old_path = old_backup_path(&cur_exe);
        if old_path.is_file() {
            let _ = fs::remove_file(old_path);
        }
    }
    cleanup_stale_updater_artifacts_in(&pending_update_dir(), APP_VERSION);
}

fn cleanup_stale_updater_artifacts_in(dir: &Path, current_version: &str) {
    let updater_copy = dir.join("updater.exe");
    if updater_copy.is_file() {
        let _ = fs::remove_file(updater_copy);
    }

    // Always prune skipped/older NSIS installers (`ver <= current_version`) and stale `.part` files,
    // even when `meta.json` has already been removed by the updater helper.
    cleanup_stale_installers_in(dir, current_version);

    let meta_path = dir.join("meta.json");
    if !meta_path.is_file() {
        return;
    }
    let Ok(raw) = fs::read_to_string(&meta_path) else {
        return;
    };
    let Ok(meta) = serde_json::from_str::<PendingUpdateMeta>(raw.trim_start_matches('\u{feff}'))
    else {
        return;
    };
    let ver = meta
        .version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if parse_semver(&ver).is_some() && !is_version_newer(&ver, current_version) {
        if let Some(name) = meta.installer_filename.as_deref().map(str::trim) {
            if is_safe_filename(name) {
                let p = dir.join(name);
                if p.is_file() {
                    let _ = fs::remove_file(p);
                }
            }
        }
        let setup_path = dir.join(format!("ToSay_{ver}_x64-setup.exe"));
        if setup_path.is_file() {
            let _ = fs::remove_file(setup_path);
        }
        let raw_exe = dir.join("ToSay.exe");
        if raw_exe.is_file() {
            let _ = fs::remove_file(raw_exe);
        }
        let _ = fs::remove_file(meta_path);
    }
}

fn old_backup_path(target_exe: &Path) -> PathBuf {
    let mut name = target_exe.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

/// Spawns the detached update helper (`pending-update/updater.exe --apply-update ...`)
/// ONLY when explicitly requested by the user. Caller should gracefully exit immediately after `Ok`.
///
/// - When `info.is_installer == true` (official NSIS installer): copies the currently running
///   `ToSay.exe` to `pending-update/updater.exe` and passes `--installer <staged_setup_exe>`.
/// - When `info.is_installer == false` (legacy raw `ToSay.exe`): copies the staged binary to
///   `pending-update/updater.exe` and passes `--source <staged_exe>`.
pub fn spawn_apply_pending_update(reopen_ui: bool) -> Result<PendingUpdateInfo, String> {
    let info = check_pending_update().ok_or_else(|| "当前没有待安装的新版本更新".to_string())?;
    let staged_artifact = PathBuf::from(&info.staged_exe_path);
    if !staged_artifact.is_file() {
        return Err("待更新安装文件不存在，请重新检查更新".to_string());
    }

    let target_exe = std::env::current_exe()
        .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let pending_dir = staged_artifact
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(pending_update_dir);
    let helper_exe = pending_dir.join("updater.exe");

    let helper_source = if info.is_installer {
        &target_exe
    } else {
        &staged_artifact
    };
    fs::copy(helper_source, &helper_exe)
        .map_err(|e| format!("无法准备更新助手文件: {e}"))?;

    let parent_pid = std::process::id();
    let mut cmd = Command::new(&helper_exe);
    cmd.arg("--apply-update");
    if info.is_installer {
        cmd.arg("--installer").arg(&staged_artifact);
    } else {
        cmd.arg("--source").arg(&staged_artifact);
    }
    cmd.arg("--target")
        .arg(&target_exe)
        .arg("--parent-pid")
        .arg(parent_pid.to_string());
    if reopen_ui {
        cmd.arg("--reopen-ui");
    }
    if storage::is_qa_isolated() {
        cmd.arg("--qa-isolated");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    cmd.spawn()
        .map_err(|e| format!("无法启动更新助手进程: {e}"))?;

    Ok(info)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ApplyUpdateMode {
    Installer(PathBuf),
    RawBinarySwap(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ApplyUpdateArgs {
    mode: ApplyUpdateMode,
    target: PathBuf,
    parent_pid: Option<u32>,
    reopen_ui: bool,
}

fn parse_apply_update_args(args: &[String]) -> Option<ApplyUpdateArgs> {
    let mut installer: Option<PathBuf> = None;
    let mut source: Option<PathBuf> = None;
    let mut target: Option<PathBuf> = None;
    let mut parent_pid: Option<u32> = None;
    let mut reopen_ui = false;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--installer" => {
                if let Some(val) = args.get(i + 1) {
                    installer = Some(PathBuf::from(val));
                    i += 2;
                    continue;
                }
            }
            "--source" => {
                if let Some(val) = args.get(i + 1) {
                    source = Some(PathBuf::from(val));
                    i += 2;
                    continue;
                }
            }
            "--target" => {
                if let Some(val) = args.get(i + 1) {
                    target = Some(PathBuf::from(val));
                    i += 2;
                    continue;
                }
            }
            "--parent-pid" => {
                if let Some(val) = args.get(i + 1) {
                    parent_pid = val.parse::<u32>().ok();
                    i += 2;
                    continue;
                }
            }
            "--reopen-ui" => {
                reopen_ui = true;
            }
            _ => {}
        }
        i += 1;
    }

    let mode = if let Some(inst) = installer {
        ApplyUpdateMode::Installer(inst)
    } else {
        ApplyUpdateMode::RawBinarySwap(source?)
    };

    Some(ApplyUpdateArgs {
        mode,
        target: target?,
        parent_pid,
        reopen_ui,
    })
}

/// Entry point when invoked as:
/// - `updater.exe --apply-update --installer <setup.exe> --target <ToSay.exe> --parent-pid <pid> [--reopen-ui]`
/// - `updater.exe --apply-update --source <ToSay.exe> --target <ToSay.exe> --parent-pid <pid> [--reopen-ui]`
pub fn run_apply_update_cli(args: &[String]) {
    if let Ok(storage) = Storage::open_default() {
        storage.init_logging("tosay-updater");
    }

    let Some(parsed) = parse_apply_update_args(args) else {
        tracing::error!("Invalid --apply-update arguments");
        return;
    };

    tracing::info!(
        "Starting local update: mode={:?}, target='{}', reopen_ui={}",
        parsed.mode,
        parsed.target.display(),
        parsed.reopen_ui
    );

    // 1. Politely shut down running daemon & close any open UI window so NSIS/swap hits zero file locks.
    request_graceful_daemon_shutdown();
    request_ui_window_close();

    // 2. Wait for the spawning parent process (UI or daemon) to exit cleanly.
    if let Some(pid) = parsed.parent_pid {
        wait_for_pid_exit(pid, Duration::from_secs(10));
    }

    // 3. Apply the update (official NSIS silent installer OR legacy atomic binary swap).
    match &parsed.mode {
        ApplyUpdateMode::Installer(installer_exe) => {
            if !installer_exe.is_file() {
                tracing::error!(
                    "Staged NSIS installer missing: '{}'",
                    installer_exe.display()
                );
                return;
            }

            // Ensure every process executing `<target>` has released the image lock before launching NSIS.
            if !wait_until_file_unlocked(&parsed.target, Duration::from_secs(12)) {
                tracing::warn!(
                    "Target '{}' still appeared locked before NSIS launch; proceeding cautiously.",
                    parsed.target.display()
                );
            }

            if let Err(err) = run_silent_nsis_installer(installer_exe) {
                tracing::error!("Silent NSIS installer upgrade failed: {err}");
                return;
            }

            // Clean up staged installer, older skipped installers, and meta.json after exit code 0.
            let installed_ver = installer_exe
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(extract_installer_version)
                .map(String::from);
            let _ = fs::remove_file(installer_exe);
            if let Some(pending_dir) = installer_exe.parent() {
                if let Some(ver) = installed_ver.as_deref() {
                    cleanup_stale_installers_in(pending_dir, ver);
                }
                let meta_path = pending_dir.join("meta.json");
                if meta_path.is_file() {
                    let _ = fs::remove_file(meta_path);
                }
            }
        }
        ApplyUpdateMode::RawBinarySwap(source_exe) => {
            if let Err(err) =
                perform_atomic_binary_swap(source_exe, &parsed.target, Duration::from_secs(12))
            {
                tracing::error!("Atomic binary swap failed: {err}");
                return;
            }

            if let Some(pending_dir) = source_exe.parent() {
                let meta_path = pending_dir.join("meta.json");
                if meta_path.is_file() {
                    let _ = fs::remove_file(meta_path);
                }
            }
            let old_path = old_backup_path(&parsed.target);
            if old_path.is_file() {
                let _ = fs::remove_file(old_path);
            }
        }
    }

    // 4. Keep Windows Run autostart pointing strictly at `<target>` if autostart is enabled (no-op in QA mode).
    if !storage::is_qa_isolated() && storage::is_launch_at_startup_enabled() {
        if let Err(err) = storage::sync_launch_at_startup_for_exe(true, &parsed.target) {
            tracing::warn!("Failed syncing Run autostart path after update: {err}");
        }
    }

    // 5. Launch the freshly installed daemon (avoiding double-launch if installer already started it),
    //    and reopen `--ui` when triggered from the Settings UI.
    if !is_daemon_reachable(Duration::from_millis(350)) {
        if let Err(err) = spawn_updated_process(&parsed.target, false) {
            tracing::error!("Failed launching updated daemon: {err}");
            return;
        }
    }

    if parsed.reopen_ui {
        thread::sleep(Duration::from_millis(450));
        if let Err(err) = spawn_updated_process(&parsed.target, true) {
            tracing::warn!("Failed reopening updated UI: {err}");
        }
    }

    tracing::info!("Local update completed cleanly.");
}

fn run_silent_nsis_installer(installer_exe: &Path) -> Result<(), String> {
    let mut cmd = Command::new(installer_exe);
    cmd.arg("/S")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let status = cmd
        .status()
        .map_err(|e| format!("failed spawning NSIS installer '{}': {e}", installer_exe.display()))?;
    if !status.success() {
        return Err(format!(
            "NSIS installer '{}' exited with status {:?}",
            installer_exe.display(),
            status.code()
        ));
    }
    Ok(())
}

/// Polls until `path` can be opened with write access (proving no running Windows image lock remains)
/// or until `max_wait` elapses. Returns `true` if unlocked or non-existent.
pub fn wait_until_file_unlocked(path: &Path, max_wait: Duration) -> bool {
    if !path.exists() {
        return true;
    }
    let deadline = Instant::now() + max_wait;
    loop {
        if OpenOptions::new().read(true).write(true).open(path).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn request_graceful_daemon_shutdown() {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    rt.block_on(async {
        let _ = tokio::time::timeout(
            Duration::from_millis(1200),
            ipc::send_request(&IpcRequest::Shutdown),
        )
        .await;
    });
}

fn is_daemon_reachable(timeout_dur: Duration) -> bool {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(async {
        matches!(
            tokio::time::timeout(timeout_dur, ipc::send_request(&IpcRequest::Ping)).await,
            Ok(Ok(_))
        )
    })
}

#[cfg(windows)]
fn request_ui_window_close() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

    let title: Vec<u16> = format!("{}\0", storage::active_ui_window_title())
        .encode_utf16()
        .collect();
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
            if !hwnd.0.is_null() {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(not(windows))]
fn request_ui_window_close() {}

#[cfg(windows)]
fn wait_for_pid_exit(pid: u32, max_wait: Duration) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let ms = max_wait.as_millis().min(u32::MAX as u128) as u32;
            let _ = WaitForSingleObject(handle, ms);
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(not(windows))]
fn wait_for_pid_exit(_pid: u32, _max_wait: Duration) {}

/// Atomically swaps `source` into `target` via `target.old`, rolling back if moving/copying `source` fails.
pub fn perform_atomic_binary_swap(
    source: &Path,
    target: &Path,
    max_wait: Duration,
) -> Result<(), String> {
    if !source.is_file() {
        return Err(format!("source binary missing: {}", source.display()));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create target dir failed: {e}"))?;
    }

    let old_path = old_backup_path(target);
    let deadline = Instant::now() + max_wait;

    let mut moved_old = false;
    if target.exists() {
        loop {
            if old_path.exists() {
                let _ = fs::remove_file(&old_path);
            }
            match fs::rename(target, &old_path) {
                Ok(()) => {
                    moved_old = true;
                    break;
                }
                Err(err) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting to replace '{}': {err}",
                            target.display()
                        ));
                    }
                    thread::sleep(Duration::from_millis(180));
                }
            }
        }
    }

    let install_res = fs::rename(source, target).or_else(|_| {
        fs::copy(source, target)?;
        let _ = fs::remove_file(source);
        Ok::<(), std::io::Error>(())
    });

    if let Err(err) = install_res {
        if moved_old && old_path.exists() {
            let _ = fs::rename(&old_path, target);
        }
        return Err(format!(
            "failed placing new binary '{}': {err}",
            target.display()
        ));
    }

    Ok(())
}

fn spawn_updated_process(target_exe: &Path, ui_mode: bool) -> Result<(), String> {
    let mut cmd = Command::new(target_exe);
    cmd.arg(if ui_mode { "--ui" } else { "--silent" });
    if storage::is_qa_isolated() {
        cmd.arg("--qa-isolated");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("spawn '{}' failed: {e}", target_exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tosay_updater_test_{}_{}",
            label,
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn semver_parsing_and_numeric_comparison() {
        assert_eq!(parse_semver("0.1.8"), Some((0, 1, 8)));
        assert_eq!(parse_semver("v1.2.10-beta.1"), Some((1, 2, 10)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_version_newer("0.1.9", "0.1.8"));
        assert!(is_version_newer("0.1.10", "0.1.2"));
        assert!(is_version_newer("0.2.0", "0.1.9"));
        assert!(is_version_newer("1.0.0", "0.9.9"));
        assert!(!is_version_newer("0.1.8", "0.1.8"));
        assert!(!is_version_newer("0.1.7", "0.1.8"));
    }

    #[test]
    fn check_pending_update_detects_installer_and_bom_and_legacy_raw_exe() {
        let dir = temp_dir("check");
        assert!(check_pending_update_in(&dir, "0.1.8").is_none());

        // 1. Explicit `installer_filename` with UTF-8 BOM (PowerShell 5.1 safe)
        let setup_name = "ToSay_0.1.9_x64-setup.exe";
        fs::write(dir.join(setup_name), b"fake-nsis-setup").unwrap();
        fs::write(
            dir.join("meta.json"),
            format!(
                "\u{feff}{{\"version\":\"v0.1.9\",\"notes\":\"官方安装包升级\",\"staged_at\":\"2026-12-15T15:00:00+08:00\",\"installer_filename\":\"{setup_name}\"}}"
            ),
        )
        .unwrap();
        let info = check_pending_update_in(&dir, "0.1.8").expect("should find NSIS installer");
        assert_eq!(info.version, "0.1.9");
        assert_eq!(info.current_version, "0.1.8");
        assert_eq!(info.notes, "官方安装包升级");
        assert!(info.is_installer);
        assert!(info.staged_exe_path.ends_with(setup_name));

        // 2. Path traversal in installer_filename must be rejected cleanly
        fs::write(
            dir.join("meta.json"),
            r#"{"version":"0.1.9","notes":"bad","installer_filename":"..\\evil.exe"}"#,
        )
        .unwrap();
        assert!(check_pending_update_in(&dir, "0.1.8").is_none());

        // 3. Same or older version gated out
        fs::write(
            dir.join("meta.json"),
            format!(r#"{{"version":"0.1.8","installer_filename":"{setup_name}"}}"#),
        )
        .unwrap();
        assert!(check_pending_update_in(&dir, "0.1.8").is_none());

        // 4. Conventional setup filename without explicit installer_filename field
        fs::write(
            dir.join("meta.json"),
            r#"{"version":"0.1.9","notes":"auto-detect"}"#,
        )
        .unwrap();
        let conv = check_pending_update_in(&dir, "0.1.8").expect("should find conventional setup");
        assert!(conv.is_installer);
        assert!(conv.staged_exe_path.ends_with(setup_name));

        // 5. Backward-compat raw `ToSay.exe` when no setup exe exists
        fs::remove_file(dir.join(setup_name)).unwrap();
        fs::write(dir.join("ToSay.exe"), b"fake-raw-exe").unwrap();
        let legacy = check_pending_update_in(&dir, "0.1.8").expect("should fall back to ToSay.exe");
        assert!(!legacy.is_installer);
        assert!(legacy.staged_exe_path.ends_with("ToSay.exe"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_stale_artifacts_removes_already_installed_installer() {
        let dir = temp_dir("cleanup");
        let setup_name = "ToSay_0.1.8_x64-setup.exe";
        fs::write(dir.join("updater.exe"), b"helper").unwrap();
        fs::write(dir.join(setup_name), b"old-setup").unwrap();
        fs::write(
            dir.join("meta.json"),
            format!(r#"{{"version":"0.1.8","installer_filename":"{setup_name}"}}"#),
        )
        .unwrap();

        cleanup_stale_updater_artifacts_in(&dir, "0.1.8");
        assert!(!dir.join("updater.exe").exists());
        assert!(!dir.join(setup_name).exists());
        assert!(!dir.join("meta.json").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_binary_swap_replaces_target_cleanly_and_rolls_back_on_missing_source() {
        let dir = temp_dir("swap");
        let target = dir.join("ToSay.exe");
        let source = dir.join("pending").join("ToSay.exe");
        fs::create_dir_all(source.parent().unwrap()).unwrap();

        fs::write(&target, b"old-v0.1.7").unwrap();
        fs::write(&source, b"new-v0.1.8").unwrap();

        perform_atomic_binary_swap(&source, &target, Duration::from_secs(2)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-v0.1.8");
        assert!(!source.exists());
        assert_eq!(fs::read(old_backup_path(&target)).unwrap(), b"old-v0.1.7");

        let err = perform_atomic_binary_swap(&source, &target, Duration::from_secs(1));
        assert!(err.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new-v0.1.8");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_apply_update_cli_flags_for_installer_and_raw_modes() {
        let inst_args: Vec<String> = vec![
            "updater.exe",
            "--apply-update",
            "--installer",
            "C:\\pending\\ToSay_0.1.9_x64-setup.exe",
            "--target",
            "C:\\Users\\demo\\AppData\\Local\\ToSay\\ToSay.exe",
            "--parent-pid",
            "4242",
            "--reopen-ui",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed_inst = parse_apply_update_args(&inst_args).unwrap();
        assert_eq!(
            parsed_inst.mode,
            ApplyUpdateMode::Installer(PathBuf::from("C:\\pending\\ToSay_0.1.9_x64-setup.exe"))
        );
        assert_eq!(
            parsed_inst.target,
            PathBuf::from("C:\\Users\\demo\\AppData\\Local\\ToSay\\ToSay.exe")
        );
        assert_eq!(parsed_inst.parent_pid, Some(4242));
        assert!(parsed_inst.reopen_ui);

        let raw_args: Vec<String> = vec![
            "updater.exe",
            "--apply-update",
            "--source",
            "C:\\pending\\ToSay.exe",
            "--target",
            "C:\\live\\ToSay.exe",
            "--parent-pid",
            "12345",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed_raw = parse_apply_update_args(&raw_args).unwrap();
        assert_eq!(
            parsed_raw.mode,
            ApplyUpdateMode::RawBinarySwap(PathBuf::from("C:\\pending\\ToSay.exe"))
        );
        assert_eq!(parsed_raw.target, PathBuf::from("C:\\live\\ToSay.exe"));
        assert_eq!(parsed_raw.parent_pid, Some(12345));
        assert!(!parsed_raw.reopen_ui);
    }

    #[test]
    fn cleanup_stale_installers_removes_skipped_older_setups_without_meta() {
        let dir = temp_dir("stale_skipped");
        fs::write(dir.join("ToSay_0.1.14_x64-setup.exe"), b"old-14").unwrap();
        fs::write(dir.join("ToSay_0.1.18_x64-setup.exe"), b"old-18").unwrap();
        fs::write(dir.join("ToSay_0.2.0_x64-setup.exe"), b"cur-20").unwrap();
        fs::write(dir.join("ToSay_0.2.1_x64-setup.exe"), b"future-21").unwrap();
        fs::write(dir.join("ToSay_0.2.1_x64-setup.exe.part"), b"partial").unwrap();

        cleanup_stale_updater_artifacts_in(&dir, "0.2.0");

        assert!(!dir.join("ToSay_0.1.14_x64-setup.exe").exists());
        assert!(!dir.join("ToSay_0.1.18_x64-setup.exe").exists());
        assert!(!dir.join("ToSay_0.2.0_x64-setup.exe").exists());
        assert!(!dir.join("ToSay_0.2.1_x64-setup.exe.part").exists());
        assert!(dir.join("ToSay_0.2.1_x64-setup.exe").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_github_release_and_sha256_manifest_strictly() {
        let payload = r#"{
            "tag_name": "v0.2.1",
            "name": "ToSay v0.2.1",
            "body": "修复多项细节并优化启动速度",
            "published_at": "2026-12-28T10:00:00Z",
            "html_url": "https://github.com/Sparidae/ToSay/releases/tag/v0.2.1",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "ToSay_0.2.1_x64-setup.exe",
                    "browser_download_url": "https://github.com/Sparidae/ToSay/releases/download/v0.2.1/ToSay_0.2.1_x64-setup.exe",
                    "size": 4012345
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/Sparidae/ToSay/releases/download/v0.2.1/SHA256SUMS.txt",
                    "size": 100
                }
            ]
        }"#;

        let rel = parse_github_release_json(payload, "0.2.0")
            .unwrap()
            .expect("should detect v0.2.1 > v0.2.0");
        assert_eq!(rel.version, "0.2.1");
        assert_eq!(rel.installer_name, "ToSay_0.2.1_x64-setup.exe");
        assert!(rel.sha256_url.is_some());

        // Same version returns None
        assert!(parse_github_release_json(payload, "0.2.1").unwrap().is_none());

        // Prerelease ignored
        let pre = payload.replace("\"prerelease\": false", "\"prerelease\": true");
        assert!(parse_github_release_json(&pre, "0.2.0").unwrap().is_none());

        let hash = "a".repeat(64);
        let sums = format!("# checksums\n{hash}  *./dist/ToSay_0.2.1_x64-setup.exe\n");
        assert_eq!(
            parse_sha256_for_filename(&sums, "ToSay_0.2.1_x64-setup.exe").as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(
            parse_sha256_for_filename("not-a-hash  ToSay_0.2.1_x64-setup.exe", "ToSay_0.2.1_x64-setup.exe"),
            None
        );
    }

    #[tokio::test]
    async fn download_and_stage_remote_release_verifies_sha256_and_rejects_tampered_binary() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let valid_payload = b"fake-nsis-installer-payload-v0.2.1-verified";
        let valid_sha: String = Sha256::digest(valid_payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let sums_body = format!("{valid_sha}  ToSay_0.2.1_x64-setup.exe\n");
        let tampered_payload = b"tampered-nsis-installer-payload";

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let valid_vec = valid_payload.to_vec();
        let tampered_vec = tampered_payload.to_vec();
        let sums_vec = sums_body.into_bytes();

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (content_type, body): (&str, &[u8]) = if first_line.contains("/SHA256SUMS.txt")
                {
                    ("text/plain", &sums_vec)
                } else if first_line.contains("/tampered.exe") {
                    ("application/octet-stream", &tampered_vec)
                } else {
                    ("application/octet-stream", &valid_vec)
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(body).await;
                let _ = sock.shutdown().await;
            }
        });

        let dir = temp_dir("remote_stage");
        fs::write(dir.join("ToSay_0.1.19_x64-setup.exe"), b"stale").unwrap();

        let rel = RemoteReleaseInfo {
            version: "0.2.1".into(),
            tag_name: "v0.2.1".into(),
            name: "ToSay v0.2.1".into(),
            notes: "新版本说明".into(),
            published_at: "2026-12-28T10:00:00Z".into(),
            html_url: "https://github.com/Sparidae/ToSay/releases/tag/v0.2.1".into(),
            installer_name: "ToSay_0.2.1_x64-setup.exe".into(),
            installer_url: format!("http://{addr}/ToSay_0.2.1_x64-setup.exe"),
            installer_size: valid_payload.len() as u64,
            sha256_url: Some(format!("http://{addr}/SHA256SUMS.txt")),
            expected_sha256: None,
        };

        let mut stages = Vec::new();
        let staged = download_and_stage_remote_release_in(&rel, &dir, "0.2.0", |p| {
            stages.push(p.stage);
        })
        .await
        .expect("verified download must stage cleanly");

        assert_eq!(staged.version, "0.2.1");
        assert!(staged.is_installer);
        assert!(dir.join("ToSay_0.2.1_x64-setup.exe").is_file());
        assert!(dir.join("meta.json").is_file());
        assert!(!dir.join("ToSay_0.1.19_x64-setup.exe").exists());
        assert!(stages.iter().any(|s| s == "verifying"));
        assert!(stages.iter().any(|s| s == "staging"));

        // Tampered download must fail SHA-256 verification and delete `.part`!
        let mut tampered_rel = rel.clone();
        tampered_rel.installer_url = format!("http://{addr}/tampered.exe");
        let dir2 = temp_dir("remote_stage_tampered");
        let err = download_and_stage_remote_release_in(&tampered_rel, &dir2, "0.2.0", |_| {})
            .await
            .expect_err("tampered download must fail SHA-256 verification");
        assert!(err.contains("SHA256"));
        assert!(!dir2.join("ToSay_0.2.1_x64-setup.exe").exists());
        assert!(!dir2.join("ToSay_0.2.1_x64-setup.exe.part").exists());
        assert!(!dir2.join("meta.json").exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir2);
    }
}
