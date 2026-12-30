//! 客户端手动“一键更新”（基于 Rune `rune-update`）。
//!
//! 流程：请求自有服务器的签名清单 `client/latest.json` → 校验 Ed25519 签名与版本 →
//! 通过 `rune-update` 的 Windows 后端下载（优先 delta，失败回退全量 `.tar.zst`）、
//! 校验 SHA-256 并 staging → 启动 `--apply-update` 助手，等待当前进程退出后替换并重启。
//! 不自动检查，只在用户点击“一键更新”时执行。

use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue};
use rune::AppHandle;
use rune_update::apply::run_if_asked;
use rune_update::config::UpdaterConfig;
use rune_update::feed::StaticJsonFeed;
use rune_update::machine::Target;
use rune_update::platform::{Platform, PlatformBuilder};
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use rune_update::trust::{SignatureMode, TrustPolicy};

use crate::ui::state::{UiState, default_token_url};

/// 当前客户端版本（来自 `Cargo.toml`）。
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 更新清单与产物在自有服务器上的路径前缀。
const UPDATE_APP: &str = "nbspeak-client";
const UPDATE_ARTIFACT: &str = "desktop";
const UPDATE_CHANNEL: &str = "stable";
const UPDATE_TARGET: &str = "windows-x64-zst";
const MANIFEST_PATH: &str = "/client/latest.json";

/// 更新清单签名公钥（Ed25519，32 字节十六进制）；对应私钥仅保存在 GitHub Secrets。
const UPDATE_PUBLIC_KEY_HEX: &str =
    "6221db7d29146db04b6189272d4ad8fdb0e92cce06d09d8b8971c710f9589832";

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

// ---------- 更新源配置 ----------

/// 更新服务基地址：运行时 `NBSPEAK_UPDATE_URL` > 编译期 `NBSPEAK_UPDATE_URL` >
/// 内置 token 服务地址（`NBSPEAK_TOKEN_URL` / 开发默认值）。
pub fn update_base_url() -> String {
    let raw = std::env::var("NBSPEAK_UPDATE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            option_env!("NBSPEAK_UPDATE_URL")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(default_token_url);
    raw.trim_end_matches('/').to_string()
}

/// 清单 URL。`rune-update` 只接受 `https://`（回环调试地址除外），因此当分发地址是
/// `http://` 时，对 feed 使用 `https://` 同主机地址，由 [`HttpTransport`] 实际降级回 HTTP；
/// 清单内容有 Ed25519 签名，完整性不依赖传输层。
fn manifest_url_for_feed(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if let Some(rest) = base.strip_prefix("http://") {
        format!("https://{rest}{MANIFEST_PATH}")
    } else {
        format!("{base}{MANIFEST_PATH}")
    }
}

fn insecure_authority(base: &str) -> Option<String> {
    let rest = base.strip_prefix("http://")?.trim_end_matches('/');
    let authority = rest.split('/').next().unwrap_or(rest);
    (!authority.is_empty()).then(|| authority.to_string())
}

fn parse_public_key(hex: &str) -> Result<[u8; 32], String> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return Err("更新公钥长度错误".to_string());
    }
    let mut out = [0u8; 32];
    for (i, pair) in bytes.chunks_exact(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16).ok_or("更新公钥格式错误")?;
        let lo = (pair[1] as char).to_digit(16).ok_or("更新公钥格式错误")?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

// ---------- 后台更新流程 ----------

/// 启动后台检查并更新（由 UI 线程调用；事件经 `AppHandle::update` 回写）。
pub fn spawn_check_and_update(app: AppHandle<UiState>) {
    let _ = thread::Builder::new()
        .name("nbspeak updater".to_string())
        .spawn(move || {
            if let Err(message) = run_update(&app) {
                if let Ok(exe) = std::env::current_exe() {
                    cleanup_after_attempt(&exe);
                }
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

fn is_cargo_target_dir(dest: &Path) -> bool {
    matches!(
        (
            dest.file_name().and_then(|n| n.to_str()),
            dest.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str())
        ),
        (Some("debug" | "release"), Some("target"))
    )
}

fn install_target() -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序：{e}"))?;
    let dest = exe
        .parent()
        .ok_or_else(|| "无法定位程序所在目录".to_string())?
        .to_path_buf();
    if is_cargo_target_dir(&dest) {
        return Err("开发构建不支持一键更新，请使用发布包运行".to_string());
    }
    Ok(exe)
}

fn is_inside_dir(path: &Path, root: &Path) -> bool {
    let root_parts: Vec<String> = root
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let path_parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    path_parts.len() >= root_parts.len()
        && root_parts
            .iter()
            .zip(path_parts.iter())
            .all(|(a, b)| a == b)
}

/// 应用更新临时目录放在 `%LOCALAPPDATA%\nbspeak\updates`，不放在用户解压目录旁边。
fn app_updates_dir_for_root(root: &Path) -> Option<std::path::PathBuf> {
    let dir = crate::identity_store::default_app_dir().join("updates");
    (!is_inside_dir(&dir, root)).then_some(dir)
}

fn cleanup_candidates(root: &Path, app_updates: Option<&Path>) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let (Some(parent), Some(name)) = (
        root.parent(),
        root.file_name().and_then(|n| n.to_str()),
    ) {
        // 旧版本默认更新目录（与解压目录同级）。
        let legacy_updates = parent.join(format!(".{name}-updates"));
        if let Some(dir) = app_updates {
            if !out.contains(&dir.to_path_buf()) {
                out.push(dir.to_path_buf());
            }
        }
        out.push(legacy_updates);
        let lowered = name.to_lowercase();
        let exact = [
            format!(".{lowered}.staged"),
            format!(".{lowered}.stage-receipt.json"),
            format!(".{lowered}.stage.lock"),
        ];
        let prefixes = [
            format!(".{lowered}.old-"),
            format!(".{lowered}.failed-"),
            format!(".{lowered}.staging-"),
            format!(".{lowered}.ready-"),
            format!(".{lowered}.repair-"),
        ];
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                let file_name = entry.file_name().to_string_lossy().to_string();
                let lower = file_name.to_lowercase();
                if exact.iter().any(|e| lower == *e)
                    || prefixes.iter().any(|p| lower.starts_with(p))
                {
                    out.push(entry.path());
                }
            }
        }
    }
    out
}

fn cleanup_update_temp_once(root: &Path, app_updates: Option<&Path>) -> bool {
    let paths = cleanup_candidates(root, app_updates);
    for path in &paths {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                let _ = std::fs::remove_dir_all(path);
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    paths
        .iter()
        .all(|path| std::fs::symlink_metadata(path).is_err())
}

fn cleanup_after_attempt(exe: &Path) {
    let Some(root) = exe.parent() else {
        return;
    };
    let app_updates = app_updates_dir_for_root(root);
    let _ = cleanup_update_temp_once(root, app_updates.as_deref());
}

/// 启动时清理上次一键更新遗留的临时目录/助手/锁文件。
/// 失败（例如更新助手尚未退出）时在后台重试一段时间，不阻塞界面启动。
pub fn spawn_startup_cleanup() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(root) = exe.parent().map(Path::to_path_buf) else {
        return;
    };
    if is_cargo_target_dir(&root) {
        return;
    }
    let app_updates = app_updates_dir_for_root(&root);
    let _ = thread::Builder::new()
        .name("nbspeak update cleanup".to_string())
        .spawn(move || {
            for _ in 0..80 {
                if cleanup_update_temp_once(&root, app_updates.as_deref()) {
                    break;
                }
                thread::sleep(Duration::from_millis(250));
            }
        });
}

fn build_platform(exe: &Path, base_url: &str) -> Result<Arc<dyn Platform>, String> {
    let public_key = parse_public_key(UPDATE_PUBLIC_KEY_HEX)?;
    let mut cfg = UpdaterConfig::new("nbspeak", CLIENT_VERSION);
    cfg.bundle_id = "com.nbspeak.client".to_string();
    cfg.auto_check = false;
    cfg.auto_install_on_ready = false;
    cfg.install_on_quit = false;
    cfg.resume_downloads = true;
    if let Some(root) = exe.parent() {
        cfg.updates_dir = app_updates_dir_for_root(root);
    }
    cfg.initial_delay = Duration::from_secs(3600);
    cfg.check_interval = Duration::from_secs(3600);
    cfg.trust = TrustPolicy {
        ed25519_public_keys: vec![public_key],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    };

    let feed = StaticJsonFeed::new(manifest_url_for_feed(base_url))
        .with_id(UPDATE_APP)
        .with_expected_identity(UPDATE_APP, UPDATE_ARTIFACT, UPDATE_CHANNEL)
        .with_preferred_targets(vec![UPDATE_TARGET.to_string()]);
    let transport = HttpTransport::new(base_url)?;
    PlatformBuilder::new(exe.to_path_buf(), cfg)
        .feed(Arc::new(feed))
        .transport(Arc::new(transport))
        .build()
        .ok_or_else(|| "当前安装方式不支持一键更新".to_string())
}

fn run_update(app: &AppHandle<UiState>) -> Result<(), String> {
    let exe = install_target()?;
    let base_url = update_base_url();
    let platform = build_platform(&exe, &base_url)?;
    match platform.check()? {
        None | Some(Target::Installed(_)) => {
            cleanup_after_attempt(&exe);
            post_event(
                app,
                UpdateEvent::UpToDate {
                    latest: CLIENT_VERSION.to_string(),
                },
            );
            Ok(())
        }
        Some(Target::External { version, .. }) => {
            cleanup_after_attempt(&exe);
            Err(format!(
                "服务器返回了需要手动安装的更新（v{version}），当前安装方式不支持自动替换"
            ))
        }
        Some(Target::Restart(version)) => {
            post_event(
                app,
                UpdateEvent::Downloading {
                    latest: version.clone(),
                },
            );
            platform.stage(&|_step, _done, _total| {})?;
            platform.install()?;
            post_event(app, UpdateEvent::Restarting { latest: version });
            Ok(())
        }
    }
}

// ---------- HTTP 传输（允许自有服务器的 HTTP 地址） ----------

struct HttpTransport {
    client: reqwest::blocking::Client,
    insecure_authority: Option<String>,
}

impl HttpTransport {
    fn new(base_url: &str) -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(900))
            .user_agent(format!("nbspeak-client/{CLIENT_VERSION}"))
            .build()
            .map_err(|e| format!("更新客户端初始化失败：{e}"))?;
        Ok(Self {
            client,
            insecure_authority: insecure_authority(base_url),
        })
    }

    fn actual_url(&self, url: &str) -> String {
        rewrite_insecure_url(url, self.insecure_authority.as_deref())
    }
}

fn rewrite_insecure_url(url: &str, insecure_authority: Option<&str>) -> String {
    let Some(authority) = insecure_authority else {
        return url.to_string();
    };
    let Some(rest) = url.strip_prefix("https://") else {
        return url.to_string();
    };
    if rest == authority || rest.starts_with(&format!("{authority}/")) {
        format!("http://{rest}")
    } else {
        url.to_string()
    }
}

impl Transport for HttpTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let url = self.actual_url(&req.url);
        let mut builder = self.client.get(&url);
        if let Some(timeout) = req.timeout {
            builder = builder.timeout(timeout);
        }
        for (name, value) in &req.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| TransportError::Policy(format!("无效请求头：{e}")))?;
            let value = HeaderValue::from_str(value)
                .map_err(|e| TransportError::Policy(format!("无效请求头值：{e}")))?;
            builder = builder.header(name, value);
        }
        let resp = builder
            .send()
            .map_err(|e| TransportError::Network(format!("请求更新服务失败：{e}")))?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        Ok(HttpResponse {
            status,
            headers,
            body: Box::new(resp),
        })
    }
}

/// 供入口函数调用：处理 `rune-update` 的 `--apply-update` 助手进程。
pub fn handle_apply_update_if_asked() {
    run_if_asked(|| None);
}

/// 由入口打印 `--version` 版本标识（`rune-update` 校验更新包版本时依赖该输出）。
pub fn version_banner() -> String {
    format!("nbspeak {CLIENT_VERSION} ({UPDATE_CHANNEL})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_key_is_valid_hex_key() {
        assert_eq!(parse_public_key(UPDATE_PUBLIC_KEY_HEX).unwrap().len(), 32);
        assert!(parse_public_key("bad").is_err());
    }

    #[test]
    fn feed_manifest_url_and_http_rewrite() {
        let base = "http://8.148.158.6:8787";
        assert_eq!(
            manifest_url_for_feed(base),
            "https://8.148.158.6:8787/client/latest.json"
        );
        let auth = insecure_authority(base);
        assert_eq!(
            rewrite_insecure_url("https://8.148.158.6:8787/client/artifacts/a.tar.zst", auth.as_deref()),
            "http://8.148.158.6:8787/client/artifacts/a.tar.zst"
        );
        assert_eq!(
            rewrite_insecure_url("https://other.example/a", auth.as_deref()),
            "https://other.example/a"
        );
        let https_base = "https://api.example.com";
        assert_eq!(insecure_authority(https_base), None);
        assert_eq!(
            manifest_url_for_feed(https_base),
            "https://api.example.com/client/latest.json"
        );
    }

    #[test]
    fn version_banner_matches_rune_update_format() {
        assert_eq!(version_banner(), format!("nbspeak {CLIENT_VERSION} (stable)"));
    }

    #[test]
    fn startup_cleanup_removes_update_temp_artifacts_and_keeps_app() {
        let base = std::env::temp_dir().join(format!(
            "nbspeak-update-cleanup-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("nbspeak");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("nbspeak-client.exe"), b"exe").unwrap();
        let sibling_updates = base.join(".nbspeak-updates");
        std::fs::create_dir_all(sibling_updates.join("ready-1")).unwrap();
        std::fs::write(sibling_updates.join("apply.log"), b"log").unwrap();
        for name in [
            ".nbspeak.old-123",
            ".nbspeak.ready-abc-1-1",
            ".nbspeak.staging-1-1",
            ".nbspeak.failed-1",
            ".nbspeak.repair-1-1",
            ".nbspeak.staged",
        ] {
            std::fs::create_dir_all(base.join(name)).unwrap();
        }
        std::fs::write(base.join(".nbspeak.stage-receipt.json"), b"{}").unwrap();
        std::fs::write(base.join(".nbspeak.stage.lock"), b"").unwrap();
        let app_updates = base.join("appdata").join("updates");
        std::fs::create_dir_all(&app_updates).unwrap();
        std::fs::write(app_updates.join("apply.log"), b"log").unwrap();
        let unrelated = base.join("keep.txt");
        std::fs::write(&unrelated, b"keep").unwrap();

        assert!(
            cleanup_update_temp_once(&root, Some(&app_updates)),
            "一次清理后不应仍有残留"
        );
        assert!(root.join("nbspeak-client.exe").is_file(), "安装目录必须保留");
        assert!(unrelated.is_file(), "不相关文件必须保留");
        assert!(!sibling_updates.exists());
        assert!(!app_updates.exists());
        for name in [
            ".nbspeak.old-123",
            ".nbspeak.ready-abc-1-1",
            ".nbspeak.staging-1-1",
            ".nbspeak.failed-1",
            ".nbspeak.repair-1-1",
            ".nbspeak.staged",
            ".nbspeak.stage-receipt.json",
            ".nbspeak.stage.lock",
        ] {
            assert!(!base.join(name).exists(), "{name} 应被清理");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
