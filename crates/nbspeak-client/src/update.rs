//! 客户端手动“一键更新”。
//!
//! 流程：请求 GitHub Releases → 选出最新的 `client-vX.Y.Z` 发布包 →
//! 若比当前版本新则下载 zip 并解压到临时目录 → 启动新版本程序作为更新助手，
//! 等待当前进程退出后覆盖安装目录并重新启动客户端。
//! 不自动轮询，只在用户点击“一键更新”时执行。

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use rune::AppHandle;
use serde::Deserialize;

use crate::ui::state::UiState;

/// 当前客户端版本（来自 `Cargo.toml`）。
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 仓库 Releases API；可用环境变量 `NBSPEAK_UPDATE_API_URL` 覆盖（测试/镜像用）。
pub const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/nbsbers/nbspeak/releases?per_page=30";

const UPDATE_FLAG: &str = "--apply-update";
const CLEANUP_ENV: &str = "NBSPEAK_UPDATE_CLEANUP";

// ---------- 状态 ----------

/// 手动更新的界面状态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    Downloading { latest: String },
    UpToDate { latest: String },
    Restarting { latest: String },
    Failed(String),
}

impl UpdateStatus {
    /// 正在检查/下载/重启：期间禁止加入房间与重复点击。
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Restarting { .. }
        )
    }

    /// 更新按钮文案。
    pub fn button_label(&self) -> &'static str {
        match self {
            UpdateStatus::Checking => "检查中…",
            UpdateStatus::Downloading { .. } => "下载中…",
            UpdateStatus::Restarting { .. } => "重启中…",
            _ => "一键更新",
        }
    }

    /// 状态提示文案（Idle 无提示）。
    pub fn message(&self) -> Option<String> {
        match self {
            UpdateStatus::Idle => None,
            UpdateStatus::Checking => Some("正在检查更新…".to_string()),
            UpdateStatus::Downloading { latest } => Some(format!("正在下载 v{latest}…")),
            UpdateStatus::UpToDate { latest } => Some(format!("已是最新版本 v{latest}")),
            UpdateStatus::Restarting { latest } => Some(format!("v{latest} 已下载，正在重启更新…")),
            UpdateStatus::Failed(message) => Some(format!("更新失败：{message}")),
        }
    }
}

/// 更新线程回传给 UI 的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    UpToDate { latest: String },
    Downloading { latest: String },
    Restarting { latest: String },
    Failed(String),
}

// ---------- 版本与 Release 解析 ----------

/// `X.Y.Z` 版本号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// 解析 `X.Y.Z`（必须为三个非负整数）。
pub fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let major = parse_num(parts.next()?)?;
    let minor = parse_num(parts.next()?)?;
    let patch = parse_num(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(Version { major, minor, patch })
}

fn parse_num(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// 解析客户端 tag `client-vX.Y.Z`。
pub fn parse_client_tag(tag: &str) -> Option<Version> {
    parse_version(tag.strip_prefix("client-v")?)
}

/// GitHub Release 的资产。
#[derive(Debug, Clone, Deserialize)]
struct GhAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
}

/// GitHub Release（只取需要的字段）。
#[derive(Debug, Clone, Deserialize)]
struct GhRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

/// 选出的客户端发布包。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClientRelease {
    version: Version,
    url: String,
}

/// 从 Releases 列表里选出最新的客户端正式版（跳过 server tag、草稿、预发布）。
fn pick_latest_client(releases: &[GhRelease]) -> Result<ClientRelease, String> {
    let mut best: Option<ClientRelease> = None;
    for rel in releases {
        if rel.draft || rel.prerelease {
            continue;
        }
        let Some(version) = parse_client_tag(&rel.tag_name) else {
            continue;
        };
        let Some(asset) = rel.assets.iter().find(|a| {
            a.name.starts_with("nbspeak-client-")
                && a.name.ends_with("-windows-x64.zip")
                && !a.browser_download_url.trim().is_empty()
        }) else {
            continue;
        };
        if best.as_ref().is_none_or(|b| version > b.version) {
            best = Some(ClientRelease {
                version,
                url: asset.browser_download_url.trim().to_string(),
            });
        }
    }
    best.ok_or_else(|| "没有找到客户端发布版本".to_string())
}

// ---------- 后台更新流程 ----------

/// 启动后台检查并更新（由 UI 线程调用；事件经 `AppHandle::update` 回写）。
pub fn spawn_check_and_update(app: AppHandle<UiState>) {
    let _ = thread::Builder::new()
        .name("nbspeak updater".to_string())
        .spawn(move || {
            if let Err(message) = run_update(&app) {
                post_event(&app, UpdateEvent::Failed(message));
            }
        });
}

fn post_event(app: &AppHandle<UiState>, event: UpdateEvent) {
    app.update(move |s, tx| {
        let restart = s.apply_update_event(event);
        tx.instant();
        if restart {
            tx.close_window();
        }
    });
}

fn api_url() -> String {
    std::env::var("NBSPEAK_UPDATE_API_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| GITHUB_RELEASES_API.to_string())
}

fn run_update(app: &AppHandle<UiState>) -> Result<(), String> {
    let current = parse_version(CLIENT_VERSION)
        .ok_or_else(|| format!("当前版本号无效：{CLIENT_VERSION}"))?;
    let (dest, exe_name) = install_target()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("更新运行时初始化失败：{e}"))?;

    let client = rt
        .block_on(async {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .user_agent(format!("nbspeak-client/{CLIENT_VERSION}"))
                .build()
        })
        .map_err(|e| format!("更新客户端初始化失败：{e}"))?;

    let release = rt.block_on(async {
        let url = api_url();
        let resp = client
            .get(&url)
            .timeout(Duration::from_secs(20))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "检查更新超时，请检查网络后重试".to_string()
                } else {
                    format!("无法连接更新服务：{e}")
                }
            })?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("更新服务返回错误（HTTP {}）", status.as_u16()));
        }
        let releases: Vec<GhRelease> = resp
            .json()
            .await
            .map_err(|e| format!("解析更新信息失败：{e}"))?;
        pick_latest_client(&releases)
    })?;

    if release.version <= current {
        post_event(
            app,
            UpdateEvent::UpToDate {
                latest: release.version.to_string(),
            },
        );
        return Ok(());
    }

    let latest = release.version.to_string();
    post_event(app, UpdateEvent::Downloading { latest: latest.clone() });

    let bytes = rt.block_on(async {
        let resp = client
            .get(&release.url)
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "下载更新包超时，请稍后重试".to_string()
                } else {
                    format!("下载更新包失败：{e}")
                }
            })?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("下载更新包失败（HTTP {}）", status.as_u16()));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("下载更新包失败：{e}"))?;
        Ok::<_, String>(bytes.to_vec())
    })?;

    let tmp = std::env::temp_dir().join(format!("nbspeak-update-{}", std::process::id()));
    if tmp.exists() {
        let _ = fs::remove_dir_all(&tmp);
    }
    let staging = tmp.join("staging");
    fs::create_dir_all(&staging).map_err(|e| format!("创建更新临时目录失败：{e}"))?;
    let zip_path = tmp.join("nbspeak-client.zip");
    fs::write(&zip_path, &bytes).map_err(|e| format!("保存更新包失败：{e}"))?;

    let staged_root = extract_and_find_root(&zip_path, &staging, &exe_name)?;
    let helper_exe = staged_root.join(&exe_name);
    spawn_helper(&helper_exe, &staged_root, &dest)?;

    post_event(app, UpdateEvent::Restarting { latest });
    Ok(())
}

fn install_target() -> Result<(PathBuf, String), String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序：{e}"))?;
    let exe_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "无法读取程序文件名".to_string())?
        .to_string();
    let dest = exe
        .parent()
        .ok_or_else(|| "无法定位程序所在目录".to_string())?
        .to_path_buf();
    let in_cargo_target = matches!(
        (dest.file_name().and_then(|n| n.to_str()), dest.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str())),
        (Some("debug" | "release"), Some("target"))
    );
    if in_cargo_target {
        return Err("开发构建不支持一键更新，请使用发布包运行".to_string());
    }
    Ok((dest, exe_name))
}

fn extract_and_find_root(
    zip_path: &Path,
    staging: &Path,
    exe_name: &str,
) -> Result<PathBuf, String> {
    let file = File::open(zip_path).map_err(|e| format!("打开更新包失败：{e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("更新包格式错误：{e}"))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取更新包失败：{e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err("更新包包含非法路径".to_string());
        };
        let out = staging.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| format!("解压更新包失败：{e}"))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("解压更新包失败：{e}"))?;
        }
        let mut output = File::create(&out).map_err(|e| format!("解压更新包失败：{e}"))?;
        io::copy(&mut entry, &mut output).map_err(|e| format!("解压更新包失败：{e}"))?;
        output.flush().map_err(|e| format!("解压更新包失败：{e}"))?;
    }
    find_exe_dir(staging, exe_name, 3)
        .ok_or_else(|| format!("更新包中未找到 {exe_name}"))
}

fn find_exe_dir(dir: &Path, exe_name: &str, depth: u32) -> Option<PathBuf> {
    if dir.join(exe_name).is_file() {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    for entry in fs::read_dir(dir).ok()?.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if let Some(found) = find_exe_dir(&entry.path(), exe_name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn spawn_helper(helper_exe: &Path, staged_root: &Path, dest: &Path) -> Result<(), String> {
    let cleanup_root = staged_root.parent().unwrap_or(staged_root);
    let mut cmd = Command::new(helper_exe);
    cmd.arg(UPDATE_FLAG)
        .arg(staged_root)
        .arg(dest)
        .arg(std::process::id().to_string())
        .env(CLEANUP_ENV, cleanup_root)
        .current_dir(staged_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动更新程序失败：{e}"))
}

// ---------- 更新助手进程 ----------

/// 入口：`nbspeak-client.exe --apply-update <staged_root> <dest_dir> <old_pid>`。
/// 返回进程退出码。
pub fn run_apply_update(args: &[String]) -> i32 {
    if args.len() < 3 {
        return 2;
    }
    let src = PathBuf::from(&args[0]);
    let dest = PathBuf::from(&args[1]);
    let pid = args[2].parse::<u32>().unwrap_or(0);
    if pid != 0 {
        wait_for_pid_exit(pid, Duration::from_secs(20));
    }

    let mut last_err: Option<io::Error> = None;
    for _ in 0..30 {
        match copy_dir_contents(&src, &dest) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    if let Some(err) = &last_err {
        show_apply_error(&format!("更新失败：无法写入安装目录（{err}），请重新下载发布包"));
    }

    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_os_string()))
        .unwrap_or_else(|| "nbspeak-client.exe".into());
    let target = dest.join(exe_name);
    if target.is_file() {
        let mut cmd = Command::new(&target);
        cmd.current_dir(&dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            cmd.creation_flags(DETACHED_PROCESS);
        }
        let _ = cmd.spawn();
    }
    if last_err.is_some() { 1 } else { 0 }
}

fn copy_dir_contents(src: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dest.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_contents(&entry.path(), &target)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    use std::ffi::c_void;
    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        thread::sleep(Duration::from_millis(500));
        return;
    }
    let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    unsafe {
        WaitForSingleObject(handle, ms);
        CloseHandle(handle);
    }
}

#[cfg(not(windows))]
fn wait_for_pid_exit(_pid: u32, _timeout: Duration) {}

#[cfg(windows)]
fn show_apply_error(message: &str) {
    use std::ffi::c_void;
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut c_void,
            text: *const u16,
            caption: *const u16,
            u_type: u32,
        ) -> i32;
    }
    let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let text = to_wide(message);
    let caption = to_wide("nbspeak 更新失败");
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), 0x10);
    }
}

#[cfg(not(windows))]
fn show_apply_error(_message: &str) {}

/// 新版本启动后延迟清理旧更新临时目录（环境变量由更新助手传给新进程）。
pub fn schedule_update_cleanup() {
    let Some(path) = std::env::var_os(CLEANUP_ENV) else {
        return;
    };
    // SAFETY: 仅在 main 启动最早期、尚无其他线程读取环境变量时调用。
    unsafe {
        std::env::remove_var(CLEANUP_ENV);
    }
    let path = PathBuf::from(path);
    let _ = thread::Builder::new()
        .name("nbspeak update cleanup".to_string())
        .spawn(move || {
            thread::sleep(Duration::from_secs(2));
            let _ = fs::remove_dir_all(path);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_and_tag_parse() {
        assert_eq!(parse_version("0.1.0"), Some(Version { major: 0, minor: 1, patch: 0 }));
        assert_eq!(parse_version("1.2.3"), Some(Version { major: 1, minor: 2, patch: 3 }));
        assert!(parse_version("1.2").is_none());
        assert!(parse_version("1.2.3-beta").is_none());
        assert!(parse_version("v1.2.3").is_none());
        assert_eq!(parse_client_tag("client-v0.2.0"), parse_version("0.2.0"));
        assert!(parse_client_tag("server-v0.2.0").is_none());
        assert!(parse_version("0.10.0").unwrap() > parse_version("0.9.9").unwrap());
    }

    #[test]
    fn picks_latest_client_release_and_skips_other_kinds() {
        let releases: Vec<GhRelease> = serde_json::from_str(
            r#"[
              {"tag_name":"server-v9.9.9","assets":[{"name":"nbspeak-server-v9.9.9-linux-x86_64.tar","browser_download_url":"https://example/server.tar"}]},
              {"tag_name":"client-v0.1.0","assets":[{"name":"nbspeak-client-v0.1.0-windows-x64.zip","browser_download_url":"https://example/c1.zip"}]},
              {"tag_name":"client-v0.2.0","draft":true,"assets":[{"name":"nbspeak-client-v0.2.0-windows-x64.zip","browser_download_url":"https://example/c2.zip"}]},
              {"tag_name":"client-v0.3.0","assets":[{"name":"nbspeak-client-v0.3.0-windows-x64.zip","browser_download_url":"https://example/c3.zip"}]},
              {"tag_name":"client-v0.2.0","assets":[{"name":"nbspeak-client-v0.2.0-windows-x64.zip","browser_download_url":"https://example/c2.zip"}]}
            ]"#,
        )
        .unwrap();
        let picked = pick_latest_client(&releases).unwrap();
        assert_eq!(picked.version, Version { major: 0, minor: 3, patch: 0 });
        assert_eq!(picked.url, "https://example/c3.zip");
        assert!(pick_latest_client(&[]).is_err());
    }

    #[test]
    fn extracts_zip_and_finds_root_with_exe() {
        let dir = std::env::temp_dir().join(format!("nbspeak-update-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("client.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("nbspeak-client-windows-x86_64/nbspeak-client.exe", opts).unwrap();
            writer.write_all(b"exe").unwrap();
            writer.start_file("nbspeak-client-windows-x86_64/models/q.txt", opts).unwrap();
            writer.write_all(b"model").unwrap();
            writer.finish().unwrap();
        }
        let staging = dir.join("staging");
        let root = extract_and_find_root(&zip_path, &staging, "nbspeak-client.exe").unwrap();
        assert!(root.ends_with("nbspeak-client-windows-x86_64"));
        assert!(root.join("nbspeak-client.exe").is_file());
        assert!(root.join("models/q.txt").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
