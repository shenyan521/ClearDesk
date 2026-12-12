//! 绿色便携版更新后端：通过 WinHTTP 查询 GitHub Releases，经 Windows CNG SHA-256 校验后原子替换并重启。
use crate::store::state::{Failure, InstallProgress, InstallStage};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winapi::shared::bcrypt::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptHashData, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE,
};
use winapi::um::winhttp::*;

pub const RELEASES_URL: &str = "https://github.com/youmikk/X-Battery/releases/latest";
pub const CLEANUP_OLD_ARG: &str = "--cleanup-old";

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/youmikk/X-Battery/releases/latest";
const MAX_API_BYTES: usize = 512 * 1024;
const MAX_SHA_BYTES: usize = 4 * 1024;
const MIN_EXE_BYTES: usize = 512 * 1024;
const MAX_EXE_BYTES: usize = 64 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortableRelease {
    pub version: String,
    pub html_url: String,
    pub exe_url: String,
    pub sha256_url: String,
}

#[derive(Debug)]
pub enum PortableCompletion {
    Checked(Option<PortableRelease>),
    Restarting,
    Canceled,
}

pub struct PortablePending {
    rx: Receiver<Result<PortableCompletion, Failure>>,
    cancel: Arc<AtomicBool>,
    progress: Option<(Arc<AtomicU8>, Arc<AtomicU8>)>,
}

impl PortablePending {
    pub fn poll(&self) -> Result<Option<PortableCompletion>, Failure> {
        match self.rx.try_recv() {
            Ok(result) => result.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Failure::Unexpected),
        }
    }

    pub fn progress(&self) -> Option<InstallProgress> {
        let (stage, percent) = self.progress.as_ref()?;
        let stage = match stage.load(Ordering::Acquire) {
            1 => InstallStage::Downloading,
            2 => InstallStage::Deploying,
            _ => InstallStage::Pending,
        };
        Some(InstallProgress {
            stage,
            percent: percent.load(Ordering::Acquire).min(100),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// 解析语义版本号（如 `v1.5.14` / `1.5.14` / `1.5.14.0`），忽略预发布标签。
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// 判断 `latest` 是否严格高于 `current`。
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// 解析 `x-battery.exe.sha256` 中的 64 位十六进制 SHA-256 摘要。
pub fn parse_sha256_file(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?;
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

/// 拆分 HTTPS URL 为 `(host, port, path_and_query)`；拒绝非 HTTPS 或含控制字符的地址。
fn parse_https_url(url: &str) -> Option<(String, u16, String)> {
    let trimmed = url.trim();
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return None;
    }
    let rest = trimmed.strip_prefix("https://")?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (authority, 443),
    };
    if host.is_empty() || port != 443 {
        return None;
    }
    Some((host.to_ascii_lowercase(), port, path.to_string()))
}

/// 仅允许从 GitHub 官方域名经 HTTPS 下载发布元数据与安装包，防止跨站劫持。
pub fn is_trusted_download_url(url: &str) -> bool {
    let Some((host, _, _)) = parse_https_url(url) else {
        return false;
    };
    host == "api.github.com"
        || host == "github.com"
        || host == "objects.githubusercontent.com"
        || host == "release-assets.githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

fn parse_release_json(bytes: &[u8], current_version: &str) -> Result<Option<PortableRelease>, Failure> {
    let release: GithubRelease =
        serde_json::from_slice(bytes).map_err(|_| Failure::Unexpected)?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    if !is_newer_version(&release.tag_name, current_version) {
        return Ok(None);
    }
    let exe = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("x-battery.exe"))
        .map(|a| a.browser_download_url.clone())
        .filter(|u| is_trusted_download_url(u));
    let sha = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("x-battery.exe.sha256"))
        .map(|a| a.browser_download_url.clone())
        .filter(|u| is_trusted_download_url(u));
    let (Some(exe_url), Some(sha256_url)) = (exe, sha) else {
        return Ok(None);
    };
    let html_url = if is_trusted_download_url(&release.html_url) {
        release.html_url
    } else {
        RELEASES_URL.to_string()
    };
    let version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    Ok(Some(PortableRelease {
        version,
        html_url,
        exe_url,
        sha256_url,
    }))
}

struct WinHttpHandle(HINTERNET);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn map_winhttp_error(code: u32) -> Failure {
    if code == 12002 {
        Failure::TimedOut
    } else {
        Failure::Windows(code as i32)
    }
}

fn http_get(
    initial_url: &str,
    accept: &str,
    max_bytes: usize,
    timeout: Duration,
    cancel: &AtomicBool,
    progress: Option<&AtomicU8>,
) -> Result<Vec<u8>, Failure> {
    let mut url = initial_url.to_string();
    let started = Instant::now();
    let agent = wide(&format!("X-Battery/{}", crate::gui::APP_VERSION));
    let session = unsafe {
        let mut h = WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        );
        if h.is_null() {
            h = WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            );
        }
        if h.is_null() {
            return Err(map_winhttp_error(crate::win32::last_error()));
        }
        WinHttpHandle(h)
    };
    unsafe {
        let mut tls: u32 = 0x0000_0800; // WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2
        let _ = WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            (&mut tls as *mut u32).cast(),
            4,
        );
        let _ = WinHttpSetTimeouts(session.0, 8000, 10_000, 15_000, 30_000);
    }

    for _hop in 0..=MAX_REDIRECTS {
        if cancel.load(Ordering::Acquire) {
            return Err(Failure::Unexpected);
        }
        if !is_trusted_download_url(&url) {
            return Err(Failure::Unexpected);
        }
        let Some((host, port, path)) = parse_https_url(&url) else {
            return Err(Failure::Unexpected);
        };
        let host_w = wide(&host);
        let conn = unsafe {
            let h = WinHttpConnect(session.0, host_w.as_ptr(), port, 0);
            if h.is_null() {
                return Err(map_winhttp_error(crate::win32::last_error()));
            }
            WinHttpHandle(h)
        };
        let verb = wide("GET");
        let path_w = wide(&path);
        let req = unsafe {
            let h = WinHttpOpenRequest(
                conn.0,
                verb.as_ptr(),
                path_w.as_ptr(),
                null(),
                null(),
                null_mut(),
                WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH,
            );
            if h.is_null() {
                return Err(map_winhttp_error(crate::win32::last_error()));
            }
            WinHttpHandle(h)
        };
        unsafe {
            // 禁用自动重定向与 Cookie，由我们逐跳校验受信任 HTTPS 域名。
            let mut zero: u32 = 0;
            let _ = WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&mut zero as *mut u32).cast(),
                4,
            );
            let mut disable: u32 = 1 | 2; // WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS
            let _ = WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&mut disable as *mut u32).cast(),
                4,
            );
        }
        let headers = wide(&format!("Accept: {accept}\r\n"));
        if unsafe {
            WinHttpSendRequest(
                req.0,
                headers.as_ptr(),
                (headers.len() - 1) as u32,
                null_mut(),
                0,
                0,
                0,
            )
        } == 0
        {
            return Err(map_winhttp_error(crate::win32::last_error()));
        }
        if unsafe { WinHttpReceiveResponse(req.0, null_mut()) } == 0 {
            return Err(map_winhttp_error(crate::win32::last_error()));
        }
        let mut status = 0u32;
        let mut status_len = 4u32;
        if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut status_len,
                null_mut(),
            )
        } == 0
        {
            return Err(map_winhttp_error(crate::win32::last_error()));
        }
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let mut loc_buf = [0u16; 2048];
            let mut loc_len = (loc_buf.len() * 2) as u32;
            if unsafe {
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    loc_buf.as_mut_ptr().cast(),
                    &mut loc_len,
                    null_mut(),
                )
            } == 0
            {
                return Err(Failure::Unexpected);
            }
            let chars = (loc_len as usize) / 2;
            let next = String::from_utf16_lossy(&loc_buf[..chars.min(loc_buf.len())])
                .trim_end_matches('\0')
                .trim()
                .to_string();
            if next.is_empty() {
                return Err(Failure::Unexpected);
            }
            url = next;
            continue;
        }
        if status != 200 {
            return Err(Failure::Windows(status as i32));
        }

        let mut total_size: Option<u64> = None;
        let mut cl_buf = [0u16; 64];
        let mut cl_len = (cl_buf.len() * 2) as u32;
        if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_CONTENT_LENGTH,
                null(),
                cl_buf.as_mut_ptr().cast(),
                &mut cl_len,
                null_mut(),
            )
        } != 0
        {
            let chars = (cl_len as usize) / 2;
            let text = String::from_utf16_lossy(&cl_buf[..chars.min(cl_buf.len())]);
            if let Ok(len) = text.trim_end_matches('\0').trim().parse::<u64>() {
                if len as usize > max_bytes {
                    return Err(Failure::Unexpected);
                }
                total_size = Some(len);
            }
        }

        let mut out = Vec::with_capacity(
            total_size
                .map(|n| (n as usize).min(max_bytes))
                .unwrap_or(16 * 1024),
        );
        let mut buf = [0u8; 32 * 1024];
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(Failure::Unexpected);
            }
            if started.elapsed() > timeout {
                return Err(Failure::TimedOut);
            }
            let mut read = 0u32;
            if unsafe {
                WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
            } == 0
            {
                return Err(map_winhttp_error(crate::win32::last_error()));
            }
            if read == 0 {
                break;
            }
            if out.len() + read as usize > max_bytes {
                return Err(Failure::Unexpected);
            }
            out.extend_from_slice(&buf[..read as usize]);
            if let (Some(prog), Some(total)) = (progress, total_size) {
                if let Some(pct) = (out.len() as u64).saturating_mul(98).checked_div(total) {
                    prog.store(pct.min(98) as u8, Ordering::Release);
                }
            }
        }
        return Ok(out);
    }
    Err(Failure::Unexpected)
}

/// 使用 Windows CNG（`bcrypt.dll`）计算字节切片的小写十六进制 SHA-256 摘要。
pub fn sha256_hex(bytes: &[u8]) -> Result<String, Failure> {
    struct Alg(BCRYPT_ALG_HANDLE);
    impl Drop for Alg {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }
    }
    struct Hash(BCRYPT_HASH_HANDLE);
    impl Drop for Hash {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    BCryptDestroyHash(self.0);
                }
            }
        }
    }

    let alg_name = wide("SHA256");
    let mut alg_raw: BCRYPT_ALG_HANDLE = null_mut();
    let st = unsafe { BCryptOpenAlgorithmProvider(&mut alg_raw, alg_name.as_ptr(), null(), 0) };
    if st < 0 {
        return Err(Failure::Windows(st));
    }
    let alg = Alg(alg_raw);

    let mut hash_raw: BCRYPT_HASH_HANDLE = null_mut();
    let st = unsafe { BCryptCreateHash(alg.0, &mut hash_raw, null_mut(), 0, null_mut(), 0, 0) };
    if st < 0 {
        return Err(Failure::Windows(st));
    }
    let hash = Hash(hash_raw);

    for chunk in bytes.chunks(1024 * 1024) {
        let st = unsafe { BCryptHashData(hash.0, chunk.as_ptr() as *mut u8, chunk.len() as u32, 0) };
        if st < 0 {
            return Err(Failure::Windows(st));
        }
    }
    let mut digest = [0u8; 32];
    let st = unsafe { BCryptFinishHash(hash.0, digest.as_mut_ptr(), digest.len() as u32, 0) };
    if st < 0 {
        return Err(Failure::Windows(st));
    }
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

#[link(name = "kernel32")]
extern "system" {
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
}

const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;

fn move_replace(from: &Path, to: &Path) -> Result<(), Failure> {
    let src = wide(&from.to_string_lossy());
    let dst = wide(&to.to_string_lossy());
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 {
        return Err(Failure::Windows(crate::win32::last_error() as i32));
    }
    Ok(())
}

/// 后台检查 GitHub Releases 最新绿色版。
pub fn start_check() -> PortablePending {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    std::thread::spawn(move || {
        let result = http_get(
            LATEST_RELEASE_API,
            "application/vnd.github+json",
            MAX_API_BYTES,
            Duration::from_secs(20),
            &cancel_bg,
            None,
        )
        .and_then(|bytes| parse_release_json(&bytes, crate::gui::APP_VERSION))
        .map(PortableCompletion::Checked);
        let final_result = if cancel_bg.load(Ordering::Acquire) {
            Ok(PortableCompletion::Canceled)
        } else {
            result
        };
        let _ = tx.send(final_result);
    });
    PortablePending {
        rx,
        cancel,
        progress: None,
    }
}

/// 后台下载新版 `x-battery.exe`、校验 SHA-256、原子替换当前可执行文件并拉起新版本。
pub fn start_install(release: PortableRelease, hidden: bool) -> PortablePending {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stage = Arc::new(AtomicU8::new(1));
    let percent = Arc::new(AtomicU8::new(0));
    let cancel_bg = Arc::clone(&cancel);
    let stage_bg = Arc::clone(&stage);
    let percent_bg = Arc::clone(&percent);

    std::thread::spawn(move || {
        let result = (|| -> Result<PortableCompletion, Failure> {
            let sha_bytes = http_get(
                &release.sha256_url,
                "application/octet-stream, text/plain",
                MAX_SHA_BYTES,
                Duration::from_secs(20),
                &cancel_bg,
                None,
            )?;
            let sha_text = std::str::from_utf8(&sha_bytes).map_err(|_| Failure::Unexpected)?;
            let expected_sha = parse_sha256_file(sha_text).ok_or(Failure::Unexpected)?;

            let exe_bytes = http_get(
                &release.exe_url,
                "application/octet-stream",
                MAX_EXE_BYTES,
                Duration::from_secs(180),
                &cancel_bg,
                Some(&percent_bg),
            )?;
            if cancel_bg.load(Ordering::Acquire) {
                return Ok(PortableCompletion::Canceled);
            }
            if exe_bytes.len() < MIN_EXE_BYTES || !exe_bytes.starts_with(b"MZ") {
                return Err(Failure::Unexpected);
            }
            let actual_sha = sha256_hex(&exe_bytes)?;
            if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
                return Err(Failure::Unexpected);
            }

            stage_bg.store(2, Ordering::Release);
            percent_bg.store(100, Ordering::Release);

            let current_exe = std::env::current_exe().map_err(|_| Failure::Unexpected)?;
            let dir = current_exe.parent().ok_or(Failure::Unexpected)?;
            let file_name = current_exe
                .file_name()
                .ok_or(Failure::Unexpected)?
                .to_string_lossy();
            let staged_new = dir.join(format!(".{file_name}.update.new"));
            let backup_old = dir.join(format!("{file_name}.old"));

            std::fs::write(&staged_new, &exe_bytes).map_err(|e| {
                Failure::Windows(e.raw_os_error().unwrap_or(5))
            })?;

            // Windows 允许对正在运行的 exe 重命名，随后再将新文件原子就位。
            if let Err(err) = move_replace(&current_exe, &backup_old) {
                let _ = std::fs::remove_file(&staged_new);
                return Err(err);
            }
            if let Err(err) = move_replace(&staged_new, &current_exe) {
                let _ = move_replace(&backup_old, &current_exe);
                let _ = std::fs::remove_file(&staged_new);
                return Err(err);
            }

            let restart_arg = if hidden {
                crate::store::RESTART_BACKGROUND_ARG
            } else {
                crate::store::RESTART_ARG
            };
            let spawn_res = std::process::Command::new(&current_exe)
                .arg(restart_arg)
                .arg(CLEANUP_OLD_ARG)
                .arg(&backup_old)
                .spawn();
            if let Err(err) = spawn_res {
                // 启动失败时尽量回滚旧版本，保证可执行文件可用。
                let _ = move_replace(&current_exe, &staged_new);
                let _ = move_replace(&backup_old, &current_exe);
                let _ = std::fs::remove_file(&staged_new);
                return Err(Failure::Windows(err.raw_os_error().unwrap_or(1)));
            }
            Ok(PortableCompletion::Restarting)
        })();

        let final_result = if cancel_bg.load(Ordering::Acquire) {
            Ok(PortableCompletion::Canceled)
        } else {
            result
        };
        let _ = tx.send(final_result);
    });

    PortablePending {
        rx,
        cancel,
        progress: Some((stage, percent)),
    }
}

/// 安全校验待清理路径：必须与当前可执行文件同目录、文件名以 `.old` 结尾且不是自身。
pub fn is_safe_old_binary(current_exe: &Path, candidate: &Path) -> bool {
    let (Some(cur_dir), Some(cand_dir)) = (current_exe.parent(), candidate.parent()) else {
        return false;
    };
    if !cur_dir
        .to_string_lossy()
        .eq_ignore_ascii_case(&cand_dir.to_string_lossy())
    {
        return false;
    }
    if current_exe
        .to_string_lossy()
        .eq_ignore_ascii_case(&candidate.to_string_lossy())
    {
        return false;
    }
    candidate
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".exe.old"))
}

/// 在后台温和重试删除上一版本重命名留下的 `.exe.old` 文件，不阻塞新进程启动。
pub fn spawn_cleanup_old(candidate: PathBuf) {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    if !is_safe_old_binary(&current_exe, &candidate) {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..20 {
            if std::fs::remove_file(&candidate).is_ok() || !candidate.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_four_part_and_prerelease() {
        assert_eq!(parse_semver("v1.5.14"), Some((1, 5, 14)));
        assert_eq!(parse_semver("1.5.14.0"), Some((1, 5, 14)));
        assert_eq!(parse_semver("V2.0.1-beta.1"), Some((2, 0, 1)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_newer_version("v1.5.15", "1.5.14"));
        assert!(is_newer_version("v1.6.0", "1.5.99"));
        assert!(!is_newer_version("v1.5.14", "1.5.14"));
        assert!(!is_newer_version("v1.5.13", "1.5.14"));
    }

    #[test]
    fn sha256_matches_known_vectors_and_parses_release_checksum_file() {
        assert_eq!(
            sha256_hex(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let line = "7013B79FED21404A8931C1553A5BD1CEF3CB18EA792B75F7E3F2D4BB4D894A00  x-battery.exe\r\n";
        assert_eq!(
            parse_sha256_file(line).as_deref(),
            Some("7013b79fed21404a8931c1553a5bd1cef3cb18ea792b75f7e3f2d4bb4d894a00")
        );
        assert!(parse_sha256_file("short  x-battery.exe").is_none());
    }

    #[test]
    fn trusted_download_url_enforces_https_and_github_hosts() {
        assert!(is_trusted_download_url(
            "https://api.github.com/repos/youmikk/X-Battery/releases/latest"
        ));
        assert!(is_trusted_download_url(
            "https://github.com/youmikk/X-Battery/releases/download/v1.5.14/x-battery.exe"
        ));
        assert!(is_trusted_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset-123/x"
        ));
        assert!(!is_trusted_download_url(
            "http://github.com/youmikk/X-Battery/releases/download/v1.5.14/x-battery.exe"
        ));
        assert!(!is_trusted_download_url(
            "https://evil.example.com/x-battery.exe"
        ));
        assert!(!is_trusted_download_url(
            "https://github.com.evil.com/x-battery.exe"
        ));
    }

    #[test]
    fn parse_github_release_extracts_verified_assets_and_filters_newer() {
        let json = br#"{
            "tag_name": "v1.5.15",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/youmikk/X-Battery/releases/tag/v1.5.15",
            "assets": [
                {
                    "name": "x-battery.exe",
                    "browser_download_url": "https://github.com/youmikk/X-Battery/releases/download/v1.5.15/x-battery.exe"
                },
                {
                    "name": "x-battery.exe.sha256",
                    "browser_download_url": "https://github.com/youmikk/X-Battery/releases/download/v1.5.15/x-battery.exe.sha256"
                }
            ]
        }"#;
        let found = parse_release_json(json, "1.5.14").unwrap().unwrap();
        assert_eq!(found.version, "1.5.15");
        assert!(found.exe_url.ends_with("x-battery.exe"));
        assert!(found.sha256_url.ends_with("x-battery.exe.sha256"));

        // 当前已是同版本或更新版本时返回 None。
        assert!(parse_release_json(json, "1.5.15").unwrap().is_none());
        assert!(parse_release_json(json, "1.6.0").unwrap().is_none());
    }

    #[test]
    fn safe_old_cleanup_only_accepts_sibling_old_suffix() {
        let cur = Path::new(r"D:\Tools\X-Battery\x-battery.exe");
        assert!(is_safe_old_binary(
            cur,
            Path::new(r"D:\Tools\X-Battery\x-battery.exe.old")
        ));
        assert!(!is_safe_old_binary(cur, cur));
        assert!(!is_safe_old_binary(
            cur,
            Path::new(r"D:\Tools\Other\x-battery.exe.old")
        ));
        assert!(!is_safe_old_binary(
            cur,
            Path::new(r"D:\Tools\X-Battery\settings.ini")
        ));
    }
}
