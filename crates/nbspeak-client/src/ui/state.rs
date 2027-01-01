//! UI 状态与纯更新逻辑（三页：身份设置、双栏主页、设置页）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rune::native_surface::{ByteFrame, ColorInfo, Format};
use rune::{AppHandle, NativeSurface, ResizeAnchor, TextEdit, Tx};
use rune_kit::SelectState;

use crate::api::{
    ApiClient, ApiError, ChannelDetail, ChannelInfo, CreatedDomain, DomainDetail, DomainSummary,
    Profile, RegisteredIdentity,
};
use crate::audio::chain::client_chain;
use crate::audio::devices::{self, AudioDevice, DEFAULT_DEVICE_ID};
use crate::audio::monitor::{self, MicTestOptions, MicTestSession};
use crate::audio_prefs::{AudioPrefs, SHARE_VOLUME_DEFAULT, SHARE_VOLUME_MAX};
use crate::capture::{self, ScreenSourceEntry, SourceKind};
use crate::clipboard::{Clipboard, MemoryClipboard};
use crate::identity_store::{
    IdentityStore, LocalIdentityStore, StoredIdentity,
};
use crate::session::p2p::ShareFrameMailbox;
use crate::session::runner::{EndReason, SessionEvent, SessionHandle, SessionOptions};
use crate::session::screen_share::{ScreenShareSnapshot, WatchPhase, WatchState};
use crate::session::snapshot::{
    ConnectionQuality, ConnectionState, Member, RoomSnapshot,
};
use crate::ui::close_flow::CloseFlow;
use crate::update::{self, UpdateEvent, UpdateStatus};

pub const DEFAULT_TOKEN_URL: &str = "http://127.0.0.1:8787";
pub const NICKNAME_MIN_LEN: usize = 1;
pub const NICKNAME_MAX_LEN: usize = 24;
pub const DOMAIN_NAME_MAX_LEN: usize = 32;
pub const CHANNEL_NAME_MAX_LEN: usize = 32;

pub const THRESHOLD_MIN: i32 = -60;
pub const THRESHOLD_MAX: i32 = -20;
pub const THRESHOLD_STEP: i32 = 1;
pub const THRESHOLD_DEFAULT: i32 = -45;

pub const MASTER_VOLUME_DEFAULT: u8 = 100;
pub const MASTER_VOLUME_STEP: u8 = 5;
pub const MEMBER_VOLUME_DEFAULT: u8 = 100;
pub const MEMBER_VOLUME_STEP: u8 = 10;
pub const MEMBER_VOLUME_MAX: u8 = 200;

pub const SHARE_VOLUME_MIN: u8 = 0;
pub const SHARE_VOLUME_STEP: u8 = 10;
pub const SHARE_VOLUME_UI_MAX: u8 = 200;
/// 默认主窗口尺寸。
pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (420.0, 640.0);
/// 观看共享时的扩展窗口尺寸（向右扩展，主播页式布局）。
pub const SHARE_WINDOW_SIZE: (f32, f32) = (1180.0, 700.0);
/// 扩展布局右侧频道/成员侧栏宽度。
pub const SHARE_SIDEBAR_WIDTH: f32 = 280.0;
/// 共享来源选择器缩略图最长边。
pub const SHARE_THUMBNAIL_MAX_SIDE: u32 = 320;

/// 来源选择器中的一条共享来源。
#[derive(Clone)]
pub struct ShareSourceItem {
    pub id: String,
    pub title: String,
    pub is_window: bool,
    pub handle: Option<isize>,
    pub width: u32,
    pub height: u32,
    pub thumbnail: Option<rune::Pixels>,
}

impl ShareSourceItem {
    /// 由枚举结果构造来源条目；未知尺寸按类型回退到 1080p/720p。
    pub fn from_entry(entry: ScreenSourceEntry) -> Self {
        let is_window = entry.kind == SourceKind::Window;
        let size_hint = if is_window {
            (1280, 720)
        } else {
            (1920, 1080)
        };
        ShareSourceItem {
            id: entry.id,
            title: entry.title,
            is_window,
            handle: entry.handle,
            width: size_hint.0,
            height: size_hint.1,
            thumbnail: None,
        }
    }
}

/// 屏幕共享来源选择弹层状态。
#[derive(Clone)]
pub struct SharePickerState {
    pub loading: bool,
    pub error: Option<String>,
    pub sources: Vec<ShareSourceItem>,
    pub selected_id: Option<String>,
    pub with_audio: bool,
}

impl SharePickerState {
    pub fn selected_source(&self) -> Option<&ShareSourceItem> {
        let id = self.selected_id.as_deref()?;
        self.sources.iter().find(|source| source.id == id)
    }
}

/// 复制反馈显示时长。
pub const COPIED_FEEDBACK: Duration = Duration::from_secs(2);

/// 主页面轮询间隔。
pub const POLL_INTERVAL: Duration = Duration::from_secs(3);

pub use crate::session::notices::{
    WARN_DENOISE_UNAVAILABLE, WARN_MIC_UNAVAILABLE, WARN_OUTPUT_UNAVAILABLE, WARN_RECONNECTING,
};

pub fn default_token_url() -> String {
    if let Ok(value) = std::env::var("NBSPEAK_TOKEN_URL") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    option_env!("NBSPEAK_TOKEN_URL")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URL)
        .to_string()
}

pub fn validate_nickname(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len < NICKNAME_MIN_LEN {
        return Err("昵称不能为空".to_string());
    }
    if len > NICKNAME_MAX_LEN {
        return Err(format!("昵称不能超过 {NICKNAME_MAX_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

pub fn validate_domain_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err("域名不能为空".to_string());
    }
    if len > DOMAIN_NAME_MAX_LEN {
        return Err(format!("域名不能超过 {DOMAIN_NAME_MAX_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

pub fn validate_channel_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err("频道名不能为空".to_string());
    }
    if len > CHANNEL_NAME_MAX_LEN {
        return Err(format!("频道名不能超过 {CHANNEL_NAME_MAX_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

/// 域名首字符（Unicode 大写），用于左栏域头像。
pub fn domain_avatar_char(name: &str) -> String {
    let trimmed = name.trim();
    match trimmed.chars().next() {
        Some(ch) => ch.to_uppercase().collect(),
        None => "?".to_string(),
    }
}

/// 当前页面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    /// 身份设置页。
    #[default]
    IdentitySetup,
    /// 双栏主页面。
    Main,
    /// 设置页。
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuTarget {
    Domain(String),
    Channel(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    DeleteChannel { channel_id: String, name: String },
    DeleteDomain { domain_id: String, name: String },
    LeaveDomain { domain_id: String, name: String },
    RotateInvite { domain_id: String, name: String },
    ResetIdentity,
}

pub enum ModalState {
    AddDomain {
        name: TextEdit,
        invite: TextEdit,
        error: Option<String>,
        submitting: bool,
    },
    CreateChannel {
        domain_id: String,
        name: TextEdit,
        error: Option<String>,
        submitting: bool,
    },
    RenameDomain {
        domain_id: String,
        name: TextEdit,
        error: Option<String>,
        submitting: bool,
    },
    RenameChannel {
        channel_id: String,
        name: TextEdit,
        error: Option<String>,
        submitting: bool,
    },
    Confirm {
        action: ConfirmAction,
        error: Option<String>,
        submitting: bool,
    },
}

impl ModalState {
    pub fn error(&self) -> Option<&str> {
        match self {
            ModalState::AddDomain { error, .. }
            | ModalState::CreateChannel { error, .. }
            | ModalState::RenameDomain { error, .. }
            | ModalState::RenameChannel { error, .. }
            | ModalState::Confirm { error, .. } => error.as_deref(),
        }
    }

    pub fn submitting(&self) -> bool {
        match self {
            ModalState::AddDomain { submitting, .. }
            | ModalState::CreateChannel { submitting, .. }
            | ModalState::RenameDomain { submitting, .. }
            | ModalState::RenameChannel { submitting, .. }
            | ModalState::Confirm { submitting, .. } => *submitting,
        }
    }

    fn set_error(&mut self, message: Option<String>) {
        match self {
            ModalState::AddDomain { error, submitting, .. }
            | ModalState::CreateChannel { error, submitting, .. }
            | ModalState::RenameDomain { error, submitting, .. }
            | ModalState::RenameChannel { error, submitting, .. }
            | ModalState::Confirm { error, submitting, .. } => {
                *error = message;
                *submitting = false;
            }
        }
    }
}

/// 整个 UI 的状态。
pub struct UiState {
    pub page: Page,
    pub token_base: String,
    pub identity_store: Option<Box<dyn IdentityStore>>,
    pub clipboard: Box<dyn Clipboard>,
    pub prefs_root: Option<PathBuf>,
    // 身份
    pub user_id: Option<String>,
    pub token: Option<String>,
    pub nickname: String,
    pub identity_input: TextEdit,
    pub identity_error: Option<String>,
    pub identity_submitting: bool,
    // 主页
    pub domains: Vec<DomainSummary>,
    pub selected_domain_id: Option<String>,
    pub detail: Option<DomainDetail>,
    pub domains_loading: bool,
    pub detail_loading: bool,
    pub main_error: Option<String>,
    pub ended_reason: Option<String>,
    pub menu: Option<MenuTarget>,
    pub modal: Option<ModalState>,
    // 语音
    pub joined_channel_id: Option<String>,
    pub joining_channel_id: Option<String>,
    pub pending_join_channel: Option<String>,
    pub session_channel_id: Option<String>,
    pub snapshot: Option<RoomSnapshot>,
    pub threshold: i32,
    pub local_muted: bool,
    pub level: f32,
    pub warnings: Vec<String>,
    pub session: Option<SessionHandle>,
    // 音量
    pub master_volume: u8,
    pub member_volumes: BTreeMap<String, u8>,
    pub share_volumes: BTreeMap<String, u8>,
    pub volume_panel_member: Option<String>,
    // 屏幕共享
    pub screen_share: ScreenShareSnapshot,
    pub share_notice: Option<String>,
    pub share_failed_stream: Option<String>,
    pub share_failed_message: Option<String>,
    pub share_picker: Option<SharePickerState>,
    pub share_surface: NativeSurface,
    pub share_frames: Option<ShareFrameMailbox>,
    pub share_frame_seq: u64,
    pub share_window_expanded: bool,
    pub share_fullscreen: bool,
    share_bridge_generation: u64,
    // 设置页
    pub settings_nickname: TextEdit,
    pub settings_error: Option<String>,
    pub settings_saving: bool,
    pub settings_status: Option<String>,
    pub input_devices: Vec<AudioDevice>,
    pub output_devices: Vec<AudioDevice>,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub denoise_enabled: bool,
    pub input_device_select: SelectState,
    pub output_device_select: SelectState,
    // 测音
    pub mic_test: Option<MicTestSession>,
    pub mic_test_active: bool,
    pub mic_test_level: f32,
    pub mic_test_error: Option<String>,
    // 反馈/桥接
    pub copied_until: Option<Instant>,
    pub last_copied: Option<String>,
    pub app_handle: Option<AppHandle<UiState>>,
    pub close_flow: CloseFlow,
    pub update: UpdateStatus,
    pub poll_generation: Arc<AtomicU64>,
    pub poll_requests: u32,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            page: Page::IdentitySetup,
            token_base: default_token_url(),
            identity_store: None,
            clipboard: Box::new(MemoryClipboard::new()),
            prefs_root: None,
            user_id: None,
            token: None,
            nickname: String::new(),
            identity_input: TextEdit::new(""),
            identity_error: None,
            identity_submitting: false,
            domains: Vec::new(),
            selected_domain_id: None,
            detail: None,
            domains_loading: false,
            detail_loading: false,
            main_error: None,
            ended_reason: None,
            menu: None,
            modal: None,
            joined_channel_id: None,
            joining_channel_id: None,
            pending_join_channel: None,
            session_channel_id: None,
            snapshot: None,
            threshold: THRESHOLD_DEFAULT,
            local_muted: false,
            level: 0.0,
            warnings: Vec::new(),
            session: None,
            master_volume: MASTER_VOLUME_DEFAULT,
            member_volumes: BTreeMap::new(),
            share_volumes: BTreeMap::new(),
            volume_panel_member: None,
            screen_share: ScreenShareSnapshot::default(),
            share_notice: None,
            share_failed_stream: None,
            share_failed_message: None,
            share_picker: None,
            share_surface: NativeSurface::new(),
            share_frames: None,
            share_frame_seq: 0,
            share_window_expanded: false,
            share_fullscreen: false,
            share_bridge_generation: 0,
            settings_nickname: TextEdit::new(""),
            settings_error: None,
            settings_saving: false,
            settings_status: None,
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            input_device: None,
            output_device: None,
            denoise_enabled: true,
            input_device_select: SelectState::default(),
            output_device_select: SelectState::default(),
            mic_test: None,
            mic_test_active: false,
            mic_test_level: 0.0,
            mic_test_error: None,
            copied_until: None,
            last_copied: None,
            app_handle: None,
            close_flow: CloseFlow::default(),
            update: UpdateStatus::default(),
            poll_generation: Arc::new(AtomicU64::new(0)),
            poll_requests: 0,
        }
    }
}

impl UiState {
    // ---------- 初始化与身份 ----------

    /// 真实应用初始化：加载本机身份与音量偏好，不触碰系统凭据的场景/单测不调用。
    pub fn init_from_storage(&mut self) {
        let root = crate::identity_store::default_app_dir();
        self.prefs_root = Some(root.clone());
        self.identity_store = Some(Box::new(LocalIdentityStore::with_default_credentials(
            &root,
        )));
        self.clipboard = Box::new(crate::clipboard::SystemClipboard);
        let prefs = AudioPrefs::load(&root);
        self.member_volumes = prefs.member_volumes;
        self.share_volumes = prefs.share_volumes;
        self.input_device = prefs.input_device;
        self.output_device = prefs.output_device;
        self.denoise_enabled = prefs.denoise_enabled;
        self.refresh_audio_devices();
        let loaded = match self.identity_store.as_ref() {
            Some(store) => store.load(),
            None => Ok(None),
        };
        match loaded {
            Ok(Some(identity)) => {
                self.apply_identity(identity);
                self.page = Page::Main;
                self.start_load_domains();
                self.restart_polling();
            }
            Ok(None) => {
                self.page = Page::IdentitySetup;
            }
            Err(message) => {
                self.page = Page::IdentitySetup;
                self.identity_error = Some(message);
            }
        }
    }

    fn apply_identity(&mut self, identity: StoredIdentity) {
        self.user_id = Some(identity.user_id);
        self.nickname = identity.nickname.clone();
        self.token = Some(identity.token);
        self.identity_input = TextEdit::new("");
        self.settings_nickname = TextEdit::new(identity.nickname);
        self.identity_error = None;
        self.identity_submitting = false;
    }

    pub fn set_identity_store(&mut self, store: Box<dyn IdentityStore>) {
        self.identity_store = Some(store);
    }

    pub fn set_clipboard(&mut self, clipboard: Box<dyn Clipboard>) {
        self.clipboard = clipboard;
    }

    pub fn set_prefs_root(&mut self, root: PathBuf) {
        self.prefs_root = Some(root);
    }

    pub fn identity_input_text(&self) -> &str {
        &self.identity_input.text
    }

    pub fn set_identity_input(&mut self, value: impl Into<String>) {
        self.identity_input = TextEdit::new(value);
    }

    pub fn settings_nickname_text(&self) -> &str {
        &self.settings_nickname.text
    }

    pub fn set_settings_nickname(&mut self, value: impl Into<String>) {
        self.settings_nickname = TextEdit::new(value);
    }

    fn api(&self) -> ApiClient {
        match &self.token {
            Some(token) => ApiClient::with_token(self.token_base.clone(), token.clone()),
            None => ApiClient::new(self.token_base.clone()),
        }
    }

    /// 身份设置页：创建身份（后台线程 + AppHandle 回写）。
    pub fn submit_identity(&mut self) {
        if self.identity_submitting {
            return;
        }
        let nickname = match validate_nickname(self.identity_input_text()) {
            Ok(name) => name,
            Err(message) => {
                self.identity_error = Some(message);
                return;
            }
        };
        self.identity_error = None;
        self.identity_submitting = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = ApiClient::new(self.token_base.clone());
        thread::spawn(move || {
            let result = client.register(&nickname);
            app.update(move |s, tx| {
                s.apply_register_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_register_result(&mut self, result: Result<RegisteredIdentity, ApiError>) {
        self.identity_submitting = false;
        match result {
            Ok(registered) => {
                let stored = StoredIdentity {
                    user_id: registered.user_id.clone(),
                    nickname: registered.nickname.clone(),
                    token: registered.token.clone(),
                };
                if let Some(store) = self.identity_store.as_ref() {
                    if let Err(message) = store.save(&stored) {
                        self.identity_error = Some(message);
                        return;
                    }
                }
                self.apply_identity(stored);
                self.page = Page::Main;
                self.start_load_domains();
                self.restart_polling();
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                } else {
                    self.identity_error = Some(err.message());
                }
            }
        }
    }

    /// 处理 401：清除凭证与残留会话并回到身份设置页。
    pub fn handle_unauthorized(&mut self) {
        if let Some(store) = self.identity_store.as_ref() {
            let _ = store.clear();
        }
        self.release_session_now();
        self.clear_main_state();
        self.user_id = None;
        self.token = None;
        self.nickname.clear();
        self.identity_submitting = false;
        self.settings_saving = false;
        self.identity_error = Some("本机身份已失效".to_string());
        self.page = Page::IdentitySetup;
        self.master_volume = MASTER_VOLUME_DEFAULT;
        self.invalidate_polling();
    }

    fn release_session_now(&mut self) {
        self.stop_mic_test();
        if let Some(handle) = self.session.take() {
            let _ = handle.leave();
            // Drop 句柄：命令通道关闭后会话线程同样走 Left 清理路径并释放音频设备。
            drop(handle);
        }
        self.clear_voice_state();
    }

    fn clear_main_state(&mut self) {
        self.domains.clear();
        self.selected_domain_id = None;
        self.detail = None;
        self.domains_loading = false;
        self.detail_loading = false;
        self.main_error = None;
        self.ended_reason = None;
        self.menu = None;
        self.modal = None;
        self.volume_panel_member = None;
        self.share_picker = None;
        self.share_notice = None;
        self.share_failed_stream = None;
        self.share_failed_message = None;
        self.screen_share = ScreenShareSnapshot::default();
        self.share_fullscreen = false;
        self.share_surface.clear();
    }

    // ---------- 域列表与详情 ----------

    pub fn start_load_domains(&mut self) {
        self.domains_loading = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.list_domains();
            app.update(move |s, tx| {
                s.apply_domains_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_domains_result(&mut self, result: Result<Vec<DomainSummary>, ApiError>) {
        self.domains_loading = false;
        match result {
            Ok(list) => {
                self.domains = list;
                let current_ok = self
                    .selected_domain_id
                    .as_ref()
                    .is_some_and(|id| self.domains.iter().any(|d| &d.domain_id == id));
                if !current_ok {
                    self.selected_domain_id = self.domains.first().map(|d| d.domain_id.clone());
                    self.detail = None;
                }
                self.main_error = None;
                if let Some(id) = self.selected_domain_id.clone() {
                    self.start_load_detail(&id);
                } else {
                    self.detail = None;
                    self.detail_loading = false;
                }
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                } else {
                    self.main_error = Some(err.message());
                }
            }
        }
    }

    pub fn select_domain(&mut self, domain_id: &str) {
        self.menu = None;
        self.modal = None;
        self.main_error = None;
        if self.selected_domain_id.as_deref() == Some(domain_id) && self.detail.is_some() {
            self.restart_polling();
            return;
        }
        self.selected_domain_id = Some(domain_id.to_string());
        self.detail = None;
        self.start_load_detail(domain_id);
        self.restart_polling();
    }

    fn start_load_detail(&mut self, domain_id: &str) {
        self.detail_loading = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        let domain_id = domain_id.to_string();
        let request_id = domain_id.clone();
        thread::spawn(move || {
            let result = client.domain_detail(&request_id);
            app.update(move |s, tx| {
                s.apply_domain_detail_result(&domain_id, result);
                tx.instant();
            });
        });
    }

    fn spawn_detail_refresh(&mut self) {
        if self.detail_loading {
            return;
        }
        let Some(domain_id) = self.selected_domain_id.clone() else {
            return;
        };
        self.poll_requests = self.poll_requests.saturating_add(1);
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.domain_detail(&domain_id);
            app.update(move |s, tx| {
                s.apply_domain_detail_result(&domain_id, result);
                tx.instant();
            });
        });
    }

    pub fn apply_domain_detail_result(
        &mut self,
        domain_id: &str,
        result: Result<DomainDetail, ApiError>,
    ) {
        if self.selected_domain_id.as_deref() != Some(domain_id) {
            return;
        }
        self.detail_loading = false;
        match result {
            Ok(detail) => {
                if let Some(domain) = self
                    .domains
                    .iter_mut()
                    .find(|d| d.domain_id == domain_id)
                {
                    domain.name = detail.name.clone();
                    domain.role = detail.role.clone();
                    domain.is_owner = detail.is_owner;
                }
                self.detail = Some(detail);
                self.main_error = None;
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                } else {
                    self.main_error = Some(err.message());
                }
            }
        }
    }

    // ---------- 轮询 ----------

    pub fn invalidate_polling(&self) {
        self.poll_generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn restart_polling(&self) {
        let generation = self.poll_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let generator = Arc::clone(&self.poll_generation);
        thread::spawn(move || loop {
            thread::sleep(POLL_INTERVAL);
            if generator.load(Ordering::SeqCst) != generation {
                break;
            }
            let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let alive_check = Arc::clone(&alive);
            let generator_check = Arc::clone(&generator);
            app.update(move |s, tx| {
                if generator_check.load(Ordering::SeqCst) != generation || s.page != Page::Main {
                    alive_check.store(false, Ordering::SeqCst);
                } else {
                    s.poll_tick();
                }
                tx.instant();
            });
            if !alive.load(Ordering::SeqCst) {
                break;
            }
        });
    }

    /// 主页面轮询一拍：刷新当前域详情（仅主页面）。
    pub fn poll_tick(&mut self) {
        if self.page == Page::Main && self.closing_guard() && self.token.is_some() {
            self.spawn_detail_refresh();
        }
    }

    fn closing_guard(&self) -> bool {
        !self.is_closing()
    }

    // ---------- 菜单 ----------

    pub fn open_domain_menu(&mut self, domain_id: &str) {
        self.menu = Some(MenuTarget::Domain(domain_id.to_string()));
        self.modal = None;
    }

    pub fn open_channel_menu(&mut self, channel_id: &str) {
        self.menu = Some(MenuTarget::Channel(channel_id.to_string()));
        self.modal = None;
    }

    pub fn close_menu(&mut self) {
        self.menu = None;
    }

    pub fn is_domain_menu_open(&self, domain_id: &str) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| matches!(m, MenuTarget::Domain(id) if id == domain_id))
    }

    pub fn is_channel_menu_open(&self, channel_id: &str) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| matches!(m, MenuTarget::Channel(id) if id == channel_id))
    }

    pub fn copy_text(&mut self, text: &str) {
        if self.clipboard.copy(text).is_ok() {
            self.last_copied = Some(text.to_string());
            self.copied_until = Some(Instant::now() + COPIED_FEEDBACK);
            if let Some(app) = self.app_handle.clone() {
                thread::spawn(move || {
                    thread::sleep(COPIED_FEEDBACK);
                    app.update(|s, tx| {
                        s.copied_until = None;
                        tx.instant();
                    });
                });
            }
        }
    }

    pub fn copy_domain_name(&mut self, domain_id: &str) {
        let name = self
            .domains
            .iter()
            .find(|d| d.domain_id == domain_id)
            .map(|d| d.name.clone())
            .or_else(|| {
                self.detail
                    .as_ref()
                    .filter(|d| d.domain_id == domain_id)
                    .map(|d| d.name.clone())
            });
        if let Some(name) = name {
            self.copy_text(&name);
        }
        self.close_menu();
    }

    pub fn copy_invite_code(&mut self) {
        if let Some(detail) = &self.detail {
            if detail.is_owner {
                if let Some(code) = detail.invite_code.clone() {
                    self.copy_text(&code);
                }
            }
        }
        self.close_menu();
    }

    pub fn copy_channel_name(&mut self, channel_id: &str) {
        let name = self
            .detail
            .as_ref()
            .and_then(|d| d.channels.iter().find(|c| c.channel_id == channel_id))
            .map(|c| c.name.clone());
        if let Some(name) = name {
            self.copy_text(&name);
        }
        self.close_menu();
    }

    pub fn show_copied(&self) -> bool {
        self.copied_until
            .is_some_and(|until| Instant::now() < until)
    }

    // ---------- 弹层与操作 ----------

    pub fn open_add_domain(&mut self) {
        self.close_menu();
        self.modal = Some(ModalState::AddDomain {
            name: TextEdit::new(""),
            invite: TextEdit::new(""),
            error: None,
            submitting: false,
        });
    }

    pub fn open_create_channel(&mut self, domain_id: &str) {
        self.close_menu();
        self.modal = Some(ModalState::CreateChannel {
            domain_id: domain_id.to_string(),
            name: TextEdit::new(""),
            error: None,
            submitting: false,
        });
    }

    pub fn open_rename_domain(&mut self, domain_id: &str) {
        self.close_menu();
        let name = self
            .domains
            .iter()
            .find(|d| d.domain_id == domain_id)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        self.modal = Some(ModalState::RenameDomain {
            domain_id: domain_id.to_string(),
            name: TextEdit::new(name),
            error: None,
            submitting: false,
        });
    }

    pub fn open_rename_channel(&mut self, channel_id: &str) {
        self.close_menu();
        let name = self
            .detail
            .as_ref()
            .and_then(|d| d.channels.iter().find(|c| c.channel_id == channel_id))
            .map(|c| c.name.clone())
            .unwrap_or_default();
        self.modal = Some(ModalState::RenameChannel {
            channel_id: channel_id.to_string(),
            name: TextEdit::new(name),
            error: None,
            submitting: false,
        });
    }

    pub fn open_confirm(&mut self, action: ConfirmAction) {
        self.close_menu();
        self.modal = Some(ModalState::Confirm {
            action,
            error: None,
            submitting: false,
        });
    }

    pub fn request_delete_channel(&mut self, channel_id: &str) {
        let name = self
            .detail
            .as_ref()
            .and_then(|d| d.channels.iter().find(|c| c.channel_id == channel_id))
            .map(|c| c.name.clone())
            .unwrap_or_default();
        self.open_confirm(ConfirmAction::DeleteChannel {
            channel_id: channel_id.to_string(),
            name,
        });
    }

    pub fn request_delete_domain(&mut self, domain_id: &str) {
        let name = self
            .domains
            .iter()
            .find(|d| d.domain_id == domain_id)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        self.open_confirm(ConfirmAction::DeleteDomain {
            domain_id: domain_id.to_string(),
            name,
        });
    }

    pub fn request_leave_domain(&mut self, domain_id: &str) {
        let name = self
            .domains
            .iter()
            .find(|d| d.domain_id == domain_id)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        self.open_confirm(ConfirmAction::LeaveDomain {
            domain_id: domain_id.to_string(),
            name,
        });
    }

    pub fn request_rotate_invite(&mut self, domain_id: &str) {
        let name = self
            .domains
            .iter()
            .find(|d| d.domain_id == domain_id)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        self.open_confirm(ConfirmAction::RotateInvite {
            domain_id: domain_id.to_string(),
            name,
        });
    }

    pub fn request_reset_identity(&mut self) {
        self.open_confirm(ConfirmAction::ResetIdentity);
    }

    pub fn close_modal(&mut self) {
        self.modal = None;
    }

    pub fn submit_add_domain_create(&mut self) {
        let Some(ModalState::AddDomain {
            name,
            invite,
            submitting,
            error,
        }) = &mut self.modal
        else {
            return;
        };
        if *submitting || !invite.text.trim().is_empty() {
            return;
        }
        let trimmed = match validate_domain_name(&name.text) {
            Ok(value) => value,
            Err(message) => {
                *error = Some(message);
                return;
            }
        };
        *error = None;
        *submitting = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.create_domain(&trimmed);
            app.update(move |s, tx| {
                s.apply_create_domain_result(result);
                tx.instant();
            });
        });
    }

    pub fn submit_add_domain_join(&mut self) {
        let Some(ModalState::AddDomain {
            name,
            invite,
            submitting,
            error,
        }) = &mut self.modal
        else {
            return;
        };
        if *submitting || !name.text.trim().is_empty() {
            return;
        }
        let trimmed = invite.text.trim().to_string();
        if trimmed.is_empty() {
            *error = Some("邀请码不能为空".to_string());
            return;
        }
        *error = None;
        *submitting = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.join_domain(&trimmed);
            app.update(move |s, tx| {
                s.apply_join_domain_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_create_domain_result(&mut self, result: Result<CreatedDomain, ApiError>) {
        match result {
            Ok(created) => {
                self.modal = None;
                self.domains.push(DomainSummary {
                    domain_id: created.domain_id.clone(),
                    name: created.name,
                    role: created.role,
                    is_owner: created.is_owner,
                });
                self.selected_domain_id = Some(created.domain_id.clone());
                self.detail = None;
                self.main_error = None;
                self.start_load_detail(&created.domain_id);
                self.restart_polling();
            }
            Err(err) => self.handle_api_error_modal(err),
        }
    }

    pub fn apply_join_domain_result(&mut self, result: Result<DomainSummary, ApiError>) {
        match result {
            Ok(summary) => {
                self.modal = None;
                if !self.domains.iter().any(|d| d.domain_id == summary.domain_id) {
                    self.domains.push(summary.clone());
                }
                self.selected_domain_id = Some(summary.domain_id.clone());
                self.detail = None;
                self.main_error = None;
                self.start_load_detail(&summary.domain_id);
                self.restart_polling();
            }
            Err(err) => self.handle_api_error_modal(err),
        }
    }

    fn handle_api_error_modal(&mut self, err: ApiError) {
        if err.is_unauthorized() {
            self.handle_unauthorized();
            return;
        }
        let message = err.message();
        if let Some(modal) = &mut self.modal {
            modal.set_error(Some(message));
        } else {
            self.main_error = Some(message);
        }
    }

    pub fn submit_create_channel(&mut self) {
        let Some(ModalState::CreateChannel { domain_id, name, submitting, error }) = &mut self.modal else {
            return;
        };
        if *submitting {
            return;
        }
        let domain_id = domain_id.clone();
        let trimmed = match validate_channel_name(&name.text) {
            Ok(v) => v,
            Err(message) => {
                *error = Some(message);
                return;
            }
        };
        *error = None;
        *submitting = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.create_channel(&domain_id, &trimmed);
            app.update(move |s, tx| {
                s.apply_create_channel_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_create_channel_result(&mut self, result: Result<ChannelInfo, ApiError>) {
        match result {
            Ok(info) => {
                self.modal = None;
                if let Some(detail) = &mut self.detail {
                    detail.channels.push(ChannelDetail {
                        channel_id: info.channel_id,
                        name: info.name,
                        position: info.position,
                        participants: Vec::new(),
                    });
                    detail.channels.sort_by_key(|c| c.position);
                }
                self.main_error = None;
            }
            Err(err) => self.handle_api_error_modal(err),
        }
    }

    pub fn submit_rename_domain(&mut self) {
        let Some(ModalState::RenameDomain { domain_id, name, submitting, error }) = &mut self.modal else {
            return;
        };
        if *submitting {
            return;
        }
        let domain_id = domain_id.clone();
        let trimmed = match validate_domain_name(&name.text) {
            Ok(v) => v,
            Err(message) => {
                *error = Some(message);
                return;
            }
        };
        *error = None;
        *submitting = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.rename_domain(&domain_id, &trimmed);
            app.update(move |s, tx| {
                s.apply_rename_domain_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_rename_domain_result(&mut self, result: Result<DomainSummary, ApiError>) {
        match result {
            Ok(summary) => {
                self.modal = None;
                if let Some(domain) = self
                    .domains
                    .iter_mut()
                    .find(|d| d.domain_id == summary.domain_id)
                {
                    domain.name = summary.name.clone();
                    domain.role = summary.role.clone();
                    domain.is_owner = summary.is_owner;
                }
                if let Some(detail) = &mut self.detail {
                    if detail.domain_id == summary.domain_id {
                        detail.name = summary.name;
                        detail.role = summary.role;
                        detail.is_owner = summary.is_owner;
                    }
                }
                self.main_error = None;
            }
            Err(err) => self.handle_api_error_modal(err),
        }
    }

    pub fn submit_rename_channel(&mut self) {
        let Some(ModalState::RenameChannel { channel_id, name, submitting, error }) = &mut self.modal else {
            return;
        };
        if *submitting {
            return;
        }
        let channel_id = channel_id.clone();
        let trimmed = match validate_channel_name(&name.text) {
            Ok(v) => v,
            Err(message) => {
                *error = Some(message);
                return;
            }
        };
        *error = None;
        *submitting = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.rename_channel(&channel_id, &trimmed);
            app.update(move |s, tx| {
                s.apply_rename_channel_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_rename_channel_result(&mut self, result: Result<ChannelInfo, ApiError>) {
        match result {
            Ok(info) => {
                self.modal = None;
                if let Some(detail) = &mut self.detail {
                    if let Some(channel) = detail
                        .channels
                        .iter_mut()
                        .find(|c| c.channel_id == info.channel_id)
                    {
                        channel.name = info.name;
                    }
                }
                self.main_error = None;
            }
            Err(err) => self.handle_api_error_modal(err),
        }
    }

    /// 确认弹层：执行删除/退出/重置邀请码/重置身份。
    pub fn confirm_modal(&mut self) {
        let Some(ModalState::Confirm { action, submitting, .. }) = &self.modal else {
            return;
        };
        if *submitting {
            return;
        }
        let action = action.clone();
        match action {
            ConfirmAction::DeleteChannel { channel_id, .. } => {
                if let Some(ModalState::Confirm { submitting, error, .. }) = &mut self.modal {
                    *submitting = true;
                    *error = None;
                }
                if self.is_in_channel(&channel_id) {
                    self.release_session_now();
                }
                let Some(app) = self.app_handle.clone() else {
                    return;
                };
                let client = self.api();
                let id = channel_id.clone();
                thread::spawn(move || {
                    let result = client.delete_channel(&id);
                    app.update(move |s, tx| {
                        s.apply_delete_channel_result(&id, result);
                        tx.instant();
                    });
                });
            }
            ConfirmAction::DeleteDomain { domain_id, .. } => {
                if let Some(ModalState::Confirm { submitting, error, .. }) = &mut self.modal {
                    *submitting = true;
                    *error = None;
                }
                if self.session_is_in_domain(&domain_id) {
                    self.release_session_now();
                }
                let Some(app) = self.app_handle.clone() else {
                    return;
                };
                let client = self.api();
                let id = domain_id.clone();
                thread::spawn(move || {
                    let result = client.delete_domain(&id);
                    app.update(move |s, tx| {
                        s.apply_remove_domain_result(&id, result);
                        tx.instant();
                    });
                });
            }
            ConfirmAction::LeaveDomain { domain_id, .. } => {
                if let Some(ModalState::Confirm { submitting, error, .. }) = &mut self.modal {
                    *submitting = true;
                    *error = None;
                }
                if self.session_is_in_domain(&domain_id) {
                    self.release_session_now();
                }
                let Some(app) = self.app_handle.clone() else {
                    return;
                };
                let client = self.api();
                let id = domain_id.clone();
                thread::spawn(move || {
                    let result = client.leave_domain(&id);
                    app.update(move |s, tx| {
                        s.apply_remove_domain_result(&id, result);
                        tx.instant();
                    });
                });
            }
            ConfirmAction::RotateInvite { domain_id, .. } => {
                if let Some(ModalState::Confirm { submitting, error, .. }) = &mut self.modal {
                    *submitting = true;
                    *error = None;
                }
                let Some(app) = self.app_handle.clone() else {
                    return;
                };
                let client = self.api();
                thread::spawn(move || {
                    let result = client.rotate_invite(&domain_id);
                    app.update(move |s, tx| {
                        s.apply_rotate_invite_result(result);
                        tx.instant();
                    });
                });
            }
            ConfirmAction::ResetIdentity => {
                self.perform_reset_identity();
            }
        }
    }

    fn is_in_channel(&self, channel_id: &str) -> bool {
        self.session.is_some()
            && (self.joined_channel_id.as_deref() == Some(channel_id)
                || self.session_channel_id.as_deref() == Some(channel_id))
    }

    fn session_is_in_domain(&self, domain_id: &str) -> bool {
        self.session.is_some() && self.selected_domain_id.as_deref() == Some(domain_id)
    }

    pub fn apply_delete_channel_result(
        &mut self,
        channel_id: &str,
        result: Result<(), ApiError>,
    ) {
        match result {
            Ok(()) => {
                self.modal = None;
                if let Some(detail) = &mut self.detail {
                    detail.channels.retain(|c| c.channel_id != channel_id);
                }
                if self.is_in_channel(channel_id) {
                    self.release_session_now();
                }
                self.main_error = None;
                self.start_load_detail_current();
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                    return;
                }
                let message = err.message();
                self.main_error = Some(message.clone());
                if let Some(modal) = &mut self.modal {
                    modal.set_error(Some(message));
                }
            }
        }
    }

    pub fn apply_remove_domain_result(&mut self, domain_id: &str, result: Result<(), ApiError>) {
        match result {
            Ok(()) => {
                self.modal = None;
                let was_selected = self.selected_domain_id.as_deref() == Some(domain_id);
                self.domains.retain(|d| d.domain_id != domain_id);
                if was_selected {
                    if self.is_in_channel("") || self.session.is_some() {
                        self.release_session_now();
                    }
                    self.selected_domain_id = self.domains.first().map(|d| d.domain_id.clone());
                    self.detail = None;
                    if let Some(next) = self.selected_domain_id.clone() {
                        self.start_load_detail(&next);
                    } else {
                        self.detail_loading = false;
                    }
                }
                self.main_error = None;
                self.restart_polling();
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                    return;
                }
                let message = err.message();
                self.main_error = Some(message.clone());
                if let Some(modal) = &mut self.modal {
                    modal.set_error(Some(message));
                }
            }
        }
    }

    pub fn apply_rotate_invite_result(&mut self, result: Result<String, ApiError>) {
        match result {
            Ok(code) => {
                self.modal = None;
                if let Some(detail) = &mut self.detail {
                    detail.invite_code = Some(code);
                }
                self.main_error = None;
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                    return;
                }
                let message = err.message();
                self.main_error = Some(message.clone());
                if let Some(modal) = &mut self.modal {
                    modal.set_error(Some(message));
                }
            }
        }
    }

    fn start_load_detail_current(&mut self) {
        if let Some(id) = self.selected_domain_id.clone() {
            self.start_load_detail(&id);
        }
    }

    // ---------- 语音会话 ----------

    pub fn is_joined(&self) -> bool {
        self.joined_channel_id.is_some() && self.session.is_some() && self.snapshot.is_some()
    }

    pub fn is_joining(&self) -> bool {
        self.joining_channel_id.is_some()
    }

    pub fn is_reconnecting(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.connection == ConnectionState::Reconnecting)
    }

    pub fn connection_quality(&self) -> ConnectionQuality {
        self.snapshot
            .as_ref()
            .map(|s| s.connection_quality)
            .unwrap_or(ConnectionQuality::Unknown)
    }

    pub fn snapshot(&self) -> Option<&RoomSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn members(&self) -> &[Member] {
        self.snapshot
            .as_ref()
            .map(|s| s.members.as_slice())
            .unwrap_or(&[])
    }

    pub fn leave_voice(&mut self) {
        if self.close_flow.is_closing() {
            return;
        }
        if self.joining_channel_id.is_some() {
            return;
        }
        if let Some(session) = &self.session {
            let _ = session.leave();
        } else {
            self.clear_voice_state();
            if self.page == Page::Main {
                self.start_load_detail_current();
            }
        }
    }

    /// 兼容旧命名：底部离开按钮。
    pub fn leave_with_session(&mut self) {
        self.leave_voice();
    }

    pub fn join_channel(&mut self, channel_id: &str) {
        if self.close_flow.is_closing() || self.joining_channel_id.is_some() {
            return;
        }
        self.stop_mic_test();
        if self.joined_channel_id.as_deref() == Some(channel_id) {
            return;
        }
        if self.session.is_some() {
            // 先离开当前频道，Ended(Left) 后再进入目标频道。
            self.pending_join_channel = Some(channel_id.to_string());
            self.joining_channel_id = Some(channel_id.to_string());
            self.menu = None;
            if let Some(session) = &self.session {
                let _ = session.leave();
            }
            return;
        }
        self.start_join_channel(channel_id);
    }

    fn start_join_channel(&mut self, channel_id: &str) {
        let (Some(token), Some(_user_id)) = (self.token.clone(), self.user_id.clone()) else {
            self.handle_unauthorized();
            return;
        };
        self.joining_channel_id = Some(channel_id.to_string());
        self.menu = None;
        self.main_error = None;
        self.ended_reason = None;
        let mut options = SessionOptions::new(
            self.token_base.clone(),
            channel_id.to_string(),
            token,
        );
        options.threshold_db = self.threshold;
        options.master_volume = self.master_volume;
        options.member_volumes = self.member_volumes.clone();
        options.share_volumes = self.share_volumes.clone();
        options.input_device = self.input_device.clone();
        options.output_device = self.output_device.clone();
        options.mic_chain = client_chain(self.denoise_enabled);
        match SessionHandle::try_spawn(options) {
            Ok(mut handle) => {
                let events = if self.app_handle.is_some() {
                    handle.take_events()
                } else {
                    None
                };
                self.share_frames = Some(handle.share_frames());
                self.share_frame_seq = 0;
                self.share_bridge_generation = self.share_bridge_generation.wrapping_add(1);
                self.share_surface.clear();
                self.session = Some(handle);
                self.session_channel_id = Some(channel_id.to_string());
                if let (Some(app), Some(events)) = (self.app_handle.clone(), events) {
                    super::flow::spawn_session_bridge(events, app);
                    self.spawn_share_frame_bridge();
                }
            }
            Err(err) => {
                self.joining_channel_id = None;
                self.main_error = Some(format!("启动会话失败：{err}"));
            }
        }
    }

    fn clear_voice_state(&mut self) {
        self.joined_channel_id = None;
        self.joining_channel_id = None;
        self.pending_join_channel = None;
        self.session_channel_id = None;
        self.snapshot = None;
        self.level = 0.0;
        self.local_muted = false;
        self.warnings.clear();
        self.volume_panel_member = None;
        self.master_volume = MASTER_VOLUME_DEFAULT;
        self.screen_share = ScreenShareSnapshot::default();
        self.share_notice = None;
        self.share_failed_stream = None;
        self.share_failed_message = None;
        self.share_picker = None;
        self.share_frames = None;
        self.share_frame_seq = 0;
        self.share_bridge_generation = self.share_bridge_generation.wrapping_add(1);
        self.share_fullscreen = false;
        self.share_surface.clear();
    }

    pub fn apply_session_event(&mut self, event: SessionEvent) -> bool {
        match event {
            SessionEvent::Entered(snapshot) | SessionEvent::Snapshot(snapshot) => {
                self.apply_snapshot(snapshot);
                false
            }
            SessionEvent::Warning(text) => {
                self.set_warning(short_warning(&text));
                false
            }
            SessionEvent::ScreenShare(snapshot) => {
                self.apply_screen_share_snapshot(snapshot);
                false
            }
            SessionEvent::ScreenShareNotice(text) => {
                self.share_notice = Some(short_warning(&text));
                false
            }
            SessionEvent::Ended(reason) => {
                let pending = self.pending_join_channel.take();
                let unauthorized = matches!(reason, EndReason::Unauthorized);
                self.session = None;
                self.clear_voice_state();
                if unauthorized {
                    self.handle_unauthorized();
                    return true;
                }
                if let Some(target) = pending {
                    if matches!(reason, EndReason::Left) {
                        self.start_join_channel(&target);
                        return false;
                    }
                }
                let text = super::flow::end_reason_text(&reason);
                self.ended_reason = Some(text);
                if self.page == Page::Main {
                    self.start_load_detail_current();
                }
                true
            }
        }
    }

    pub fn apply_snapshot(&mut self, snapshot: RoomSnapshot) {
        self.level = level_from_dbfs(snapshot.meter_db);
        if let Some(local) = snapshot.members.iter().find(|m| m.is_local) {
            self.local_muted = local.muted;
        }
        if self.session_channel_id.is_none() {
            self.session_channel_id = Some(snapshot.room.clone());
        }
        self.joined_channel_id = Some(snapshot.room.clone());
        self.joining_channel_id = None;
        self.snapshot = Some(snapshot);
        self.ended_reason = None;
    }

    pub fn set_warning(&mut self, warning: impl Into<String>) {
        let warning = warning.into();
        if !warning.trim().is_empty() && !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    pub fn set_warnings(&mut self, warnings: impl IntoIterator<Item = String>) {
        self.warnings.clear();
        for w in warnings {
            self.set_warning(w);
        }
    }

    pub fn remove_warning(&mut self, warning: &str) {
        self.warnings.retain(|w| w != warning);
    }

    pub fn clear_warnings(&mut self) {
        self.warnings.clear();
    }

    /// 当前应显示的警告：显式警告 + 重连中派生警告，可多条共存并去重。
    pub fn active_warnings(&self) -> Vec<String> {
        let mut out = self.warnings.clone();
        if self.is_reconnecting() {
            let reconnect = WARN_RECONNECTING.to_string();
            if !out.contains(&reconnect) {
                out.push(reconnect);
            }
        }
        // 加入语音才显示会话级警告
        if self.joined_channel_id.is_none() {
            out.retain(|w| w == WARN_DENOISE_UNAVAILABLE || w == WARN_MIC_UNAVAILABLE || w == WARN_OUTPUT_UNAVAILABLE);
        }
        out
    }

    pub fn set_threshold(&mut self, value: i32) -> i32 {
        self.threshold = value.clamp(THRESHOLD_MIN, THRESHOLD_MAX);
        self.threshold
    }

    pub fn adjust_threshold(&mut self, steps: i32) -> i32 {
        self.set_threshold(self.threshold.saturating_add(steps.saturating_mul(THRESHOLD_STEP)))
    }

    /// 门限滑块：写状态并直接更新会话门限原子量（下一帧生效）。
    pub fn apply_threshold(&mut self, value: i32) {
        let clamped = self.set_threshold(value);
        if let Some(session) = &self.session {
            session.set_threshold_db(clamped);
        }
        if let Some(test) = &self.mic_test {
            test.set_threshold_db(clamped);
        }
    }

    pub fn toggle_muted_with_session(&mut self) -> bool {
        if !self.is_joined() {
            return self.local_muted;
        }
        let next = !self.local_muted;
        self.apply_muted(next);
        next
    }

    pub fn apply_muted(&mut self, muted: bool) {
        if let Some(session) = &self.session {
            session.set_muted(muted);
        }
        self.local_muted = muted;
        if muted {
            self.level = 0.0;
        }
    }

    pub fn toggle_mute(&mut self) {
        let _ = self.toggle_muted_with_session();
    }

    pub fn set_level(&mut self, level: f32) {
        self.level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    }

    // ---------- 音量 ----------

    pub fn set_master_volume(&mut self, value: u8) {
        let value = value.min(100);
        self.master_volume = value;
        if let Some(session) = &self.session {
            session.set_master_volume(value);
        }
    }

    pub fn master_volume_gain(&self) -> f32 {
        self.master_volume as f32 / 100.0
    }

    pub fn member_volume(&self, user_id: &str) -> u8 {
        self.member_volumes
            .get(user_id)
            .copied()
            .unwrap_or(MEMBER_VOLUME_DEFAULT)
    }

    pub fn set_member_volume(&mut self, user_id: &str, volume: u8) {
        let volume = volume.min(MEMBER_VOLUME_MAX);
        self.member_volumes.insert(user_id.to_string(), volume);
        if let Some(session) = &self.session {
            session.set_member_volume(user_id, volume);
        }
        self.save_audio_prefs();
    }

    fn save_audio_prefs(&self) {
        let Some(root) = &self.prefs_root else {
            return;
        };
        let prefs = AudioPrefs {
            member_volumes: self.member_volumes.clone(),
            share_volumes: self.share_volumes.clone(),
            input_device: self.input_device.clone(),
            output_device: self.output_device.clone(),
            denoise_enabled: self.denoise_enabled,
        };
        let _ = prefs.save(root);
    }

    // ---------- 屏幕共享 ----------

    pub fn share_volume(&self, publisher_id: &str) -> u8 {
        self.share_volumes
            .get(publisher_id)
            .copied()
            .unwrap_or(SHARE_VOLUME_DEFAULT)
    }

    pub fn set_share_volume(&mut self, publisher_id: &str, volume: u8) {
        let volume = volume.min(SHARE_VOLUME_MAX);
        self.share_volumes.insert(publisher_id.to_string(), volume);
        if let Some(session) = &self.session {
            session.set_share_volume(publisher_id, volume);
        }
        self.save_audio_prefs();
    }

    /// 是否处于扩展观看布局（连接中或已连接）。
    pub fn is_share_view(&self) -> bool {
        self.is_joined()
            && self
                .screen_share
                .watch
                .as_ref()
                .is_some_and(|watch| watch.phase.is_active())
    }

    pub fn watching_share(&self) -> Option<&WatchState> {
        self.screen_share.watch.as_ref()
    }

    pub fn is_sharing_local(&self) -> bool {
        self.screen_share.local_share.is_some()
    }

    /// 当前观看状态对应的目标窗口尺寸。
    pub fn desired_share_window_size(&self) -> (f32, f32) {
        if self.is_share_view() {
            SHARE_WINDOW_SIZE
        } else {
            DEFAULT_WINDOW_SIZE
        }
    }

    /// 根据观看状态切换窗口尺寸/锚点并维护全屏退出。
    pub fn sync_share_window(&mut self, tx: &mut Tx) {
        let want = self.is_share_view();
        if want && !self.share_window_expanded {
            tx.set_resize_anchor(ResizeAnchor::TopLeft);
            tx.resize_window(self.desired_share_window_size());
            self.share_window_expanded = true;
        } else if !want && self.share_window_expanded {
            if self.share_fullscreen {
                tx.set_full_screen(false);
                self.share_fullscreen = false;
            }
            tx.set_resize_anchor(ResizeAnchor::TopLeft);
            tx.resize_window(self.desired_share_window_size());
            self.share_window_expanded = false;
        } else if !want && self.share_fullscreen {
            tx.set_full_screen(false);
            self.share_fullscreen = false;
        }
    }

    pub fn toggle_share_fullscreen(&mut self, tx: &mut Tx) {
        if !self.is_share_view() {
            return;
        }
        self.share_fullscreen = !self.share_fullscreen;
        tx.set_full_screen(self.share_fullscreen);
    }

    fn clear_share_frame_surface(&mut self) {
        self.share_surface.clear();
        self.share_frame_seq = 0;
    }

    pub fn toggle_share_button(&mut self) {
        if !self.is_joined() {
            return;
        }
        if self.is_sharing_local() {
            self.stop_sharing();
        } else {
            self.open_share_picker();
        }
    }

    pub fn open_share_picker(&mut self) {
        if !self.is_joined() || self.is_sharing_local() {
            return;
        }
        self.share_notice = None;
        self.share_picker = Some(SharePickerState {
            loading: true,
            error: None,
            sources: Vec::new(),
            selected_id: None,
            with_audio: true,
        });
        let Some(app) = self.app_handle.clone() else {
            if let Some(picker) = &mut self.share_picker {
                picker.loading = false;
            }
            return;
        };
        capture::list_sources_async(move |result| {
            app.update(move |s, tx| {
                s.apply_share_sources_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_share_sources_result(&mut self, result: Result<Vec<ScreenSourceEntry>, String>) {
        let Some(picker) = &mut self.share_picker else {
            return;
        };
        picker.loading = false;
        match result {
            Ok(entries) => {
                let items: Vec<ShareSourceItem> = entries
                    .into_iter()
                    .map(ShareSourceItem::from_entry)
                    .collect();
                if items.is_empty() {
                    picker.error = Some("未找到可共享来源".to_string());
                    picker.sources.clear();
                    picker.selected_id = None;
                    return;
                }
                picker.selected_id = Some(items[0].id.clone());
                picker.sources = items;
                picker.error = None;
                let ids: Vec<String> = picker
                    .sources
                    .iter()
                    .map(|source| source.id.clone())
                    .collect();
                let Some(app) = self.app_handle.clone() else {
                    return;
                };
                for id in ids {
                    let app = app.clone();
                    let id_for_cb = id.clone();
                    capture::load_thumbnail_async(
                        id.clone(),
                        SHARE_THUMBNAIL_MAX_SIDE,
                        move |thumb| {
                            app.update(move |s, tx| {
                                if let Some(picker) = &mut s.share_picker {
                                    if let Some(item) = picker
                                        .sources
                                        .iter_mut()
                                        .find(|item| item.id == id_for_cb)
                                    {
                                        if let Ok(image) = thumb {
                                            item.thumbnail = Some(image.to_rune_pixels());
                                        }
                                    }
                                }
                                tx.instant();
                            });
                        },
                    );
                }
            }
            Err(_) => {
                picker.error = Some("无法获取来源".to_string());
                picker.sources.clear();
                picker.selected_id = None;
            }
        }
    }

    pub fn select_share_source(&mut self, source_id: &str) {
        if let Some(picker) = &mut self.share_picker {
            if picker.sources.iter().any(|source| source.id == source_id) {
                picker.selected_id = Some(source_id.to_string());
                picker.error = None;
            }
        }
    }

    pub fn set_share_with_audio(&mut self, enabled: bool) {
        if let Some(picker) = &mut self.share_picker {
            picker.with_audio = enabled;
        }
    }

    pub fn toggle_share_with_audio(&mut self) {
        if let Some(picker) = &mut self.share_picker {
            picker.with_audio = !picker.with_audio;
        }
    }

    pub fn cancel_share_picker(&mut self) {
        self.share_picker = None;
    }

    pub fn confirm_share_picker(&mut self) {
        if self.share_picker.is_none() {
            return;
        }
        if !self.is_joined() || self.session.is_none() {
            if let Some(picker) = &mut self.share_picker {
                picker.error = Some("未加入频道".to_string());
            }
            return;
        }
        let selected = {
            let picker = self.share_picker.as_ref().expect("已检查存在");
            match picker.selected_source().cloned() {
                Some(source) => Some((source, picker.with_audio)),
                None => None,
            }
        };
        let Some((source, with_audio)) = selected else {
            if let Some(picker) = &mut self.share_picker {
                picker.error = Some("未选择来源".to_string());
            }
            return;
        };
        if let Some(session) = &self.session {
            session.start_share(
                source.id,
                source.title,
                source.width,
                source.height,
                source.is_window,
                source.handle,
                with_audio,
            );
        }
        self.share_picker = None;
        self.share_notice = None;
        self.share_failed_stream = None;
        self.share_failed_message = None;
    }

    pub fn stop_sharing(&mut self) {
        if let Some(session) = &self.session {
            session.stop_share();
        }
        self.screen_share.local_share = None;
        self.share_picker = None;
    }

    /// 点击共享条目：同一条目停止观看，其他条目切换观看。
    pub fn toggle_watch_share(&mut self, stream_id: &str) {
        if !self.is_joined() {
            return;
        }
        if let Some(watch) = &self.screen_share.watch {
            if watch.stream_id == stream_id && watch.phase.is_active() {
                self.stop_watching();
                return;
            }
        }
        self.start_watching_stream(stream_id);
    }

    fn start_watching_stream(&mut self, stream_id: &str) {
        let Some(share) = self
            .screen_share
            .shares
            .iter()
            .find(|share| share.stream_id == stream_id)
            .cloned()
        else {
            return;
        };
        if let Some(session) = &self.session {
            session.watch_share(stream_id);
        }
        self.share_notice = None;
        self.share_failed_stream = None;
        self.share_failed_message = None;
        self.clear_share_frame_surface();
        self.screen_share.watch = Some(WatchState {
            stream_id: share.stream_id,
            publisher_id: share.publisher_id,
            publisher_name: share.publisher_name,
            phase: WatchPhase::Connecting,
            system_audio_available: share.has_audio,
        });
    }

    pub fn stop_watching(&mut self) {
        if let Some(session) = &self.session {
            session.stop_watching();
        }
        self.screen_share.watch = None;
        self.share_failed_stream = None;
        self.share_failed_message = None;
        self.clear_share_frame_surface();
    }

    pub fn retry_watch(&mut self) {
        if let Some(stream_id) = self.share_failed_stream.clone() {
            if self.screen_share.shares.iter().any(|s| s.stream_id == stream_id) {
                self.start_watching_stream(&stream_id);
            } else {
                self.share_failed_stream = None;
                self.share_failed_message = None;
            }
            return;
        }
        if let Some(session) = &self.session {
            session.retry_watch();
        }
    }

    pub fn apply_screen_share_snapshot(&mut self, snapshot: ScreenShareSnapshot) {
        let previous_stream = self
            .screen_share
            .watch
            .as_ref()
            .map(|watch| watch.stream_id.clone());
        let failed = snapshot.watch.as_ref().and_then(|watch| match &watch.phase {
            WatchPhase::Failed(message) => Some((watch.stream_id.clone(), message.clone())),
            _ => None,
        });
        if let Some((stream_id, message)) = failed {
            self.share_failed_stream = Some(stream_id);
            self.share_failed_message = Some(message);
            let mut cleaned = snapshot;
            cleaned.watch = None;
            self.screen_share = cleaned;
            self.clear_share_frame_surface();
            return;
        }
        if let Some(watch) = &snapshot.watch {
            if previous_stream.as_deref() != Some(watch.stream_id.as_str()) {
                self.clear_share_frame_surface();
            }
            if self.share_failed_stream.as_deref() == Some(watch.stream_id.as_str()) {
                self.share_failed_stream = None;
                self.share_failed_message = None;
            }
        } else {
            if self.screen_share.watch.is_some() {
                self.clear_share_frame_surface();
            }
            let failed_still_exists = self
                .share_failed_stream
                .as_ref()
                .is_some_and(|id| snapshot.shares.iter().any(|share| &share.stream_id == id));
            if !failed_still_exists {
                self.share_failed_stream = None;
                self.share_failed_message = None;
            }
        }
        if snapshot.local_share.is_some() {
            self.share_picker = None;
        }
        self.screen_share = snapshot;
    }

    pub fn apply_share_frame(&mut self) -> bool {
        if !self.is_share_view() {
            return false;
        }
        let Some(frames) = &self.share_frames else {
            return false;
        };
        let seq = frames.seq();
        if seq == self.share_frame_seq {
            return false;
        }
        let Some(frame) = frames.latest() else {
            return false;
        };
        self.share_frame_seq = seq;
        let bytes = ByteFrame::new(
            frame.width,
            frame.height,
            Format::Rgbx,
            ColorInfo::default(),
            [frame.rgba.clone(), Vec::new()],
        );
        let _ = self.share_surface.push_bytes(bytes, seq);
        true
    }

    fn spawn_share_frame_bridge(&self) {
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let generation = self.share_bridge_generation;
        let _ = thread::Builder::new()
            .name("nbspeak share frames".to_string())
            .spawn(move || {
                let frame_step = Duration::from_millis(33);
                let mut next = Instant::now() + frame_step;
                loop {
                    let now = Instant::now();
                    if next > now {
                        thread::sleep(next - now);
                    }
                    next += frame_step;
                    if next < Instant::now() {
                        next = Instant::now() + frame_step;
                    }
                    let keep = Arc::new(std::sync::atomic::AtomicBool::new(true));
                    let keep_check = Arc::clone(&keep);
                    app.update(move |s, tx| {
                        if s.share_bridge_generation != generation || s.session.is_none() {
                            keep_check.store(false, Ordering::SeqCst);
                        } else if s.apply_share_frame() {
                            tx.instant();
                        }
                    });
                    if !keep.load(Ordering::SeqCst) {
                        break;
                    }
                }
            });
    }

    // ---------- 音频设备 ----------

    /// 刷新系统输入/输出设备列表（设备插拔后重新打开设置页可见）。
    pub fn refresh_audio_devices(&mut self) {
        self.input_devices = devices::list_input_devices();
        self.output_devices = devices::list_output_devices();
    }

    /// 设置页输入设备下拉当前选中项 ID（缺失时回退“系统默认”）。
    pub fn input_device_option(&self) -> &str {
        self.input_device
            .as_deref()
            .filter(|id| self.input_devices.iter().any(|d| d.id == *id))
            .unwrap_or(DEFAULT_DEVICE_ID)
    }

    /// 设置页输出设备下拉当前选中项 ID（缺失时回退“系统默认”）。
    pub fn output_device_option(&self) -> &str {
        self.output_device
            .as_deref()
            .filter(|id| self.output_devices.iter().any(|d| d.id == *id))
            .unwrap_or(DEFAULT_DEVICE_ID)
    }

    /// 选择输入设备并持久化；`None` 表示系统默认。
    pub fn set_input_device(&mut self, device_id: Option<String>) {
        if self.mic_test_active {
            return;
        }
        self.input_device = device_id;
        self.save_audio_prefs();
    }

    /// 选择输出设备并持久化；`None` 表示系统默认。
    pub fn set_output_device(&mut self, device_id: Option<String>) {
        if self.mic_test_active {
            return;
        }
        self.output_device = device_id;
        self.save_audio_prefs();
    }

    /// 降噪开关：仅非语音/测音中可修改并持久化（下一场语音使用）。
    pub fn set_denoise_enabled(&mut self, enabled: bool) {
        if self.session.is_some() || self.mic_test_active {
            return;
        }
        self.denoise_enabled = enabled;
        self.save_audio_prefs();
    }

    /// 开始/停止设置页测音。
    pub fn toggle_mic_test(&mut self) {
        if self.mic_test_active {
            self.stop_mic_test();
        } else {
            self.start_mic_test();
        }
    }

    /// 开始测音：采集选中输入设备，按当前处理配置直接播放到选中输出设备。
    pub fn start_mic_test(&mut self) {
        if self.mic_test_active || self.session.is_some() || self.is_closing() {
            return;
        }
        self.mic_test_error = None;
        let options = MicTestOptions {
            input_device: self.input_device.clone(),
            output_device: self.output_device.clone(),
            threshold_db: self.threshold,
            chain: client_chain(self.denoise_enabled),
        };
        match monitor::start(options) {
            Ok(session) => {
                let meter = session.meter_shared();
                let stop = session.stop_flag();
                let warnings = session.warning_shared();
                self.mic_test = Some(session);
                self.mic_test_active = true;
                self.mic_test_level = 0.0;
                self.spawn_mic_test_bridge(meter, stop, warnings);
            }
            Err(message) => {
                self.mic_test_active = false;
                self.mic_test_level = 0.0;
                self.mic_test_error = Some(short_mic_test_error(&message));
            }
        }
    }

    /// 停止测音并释放输入/输出设备。
    pub fn stop_mic_test(&mut self) {
        if let Some(mut session) = self.mic_test.take() {
            session.stop();
        }
        self.mic_test_active = false;
        self.mic_test_level = 0.0;
        self.mic_test_error = None;
    }

    fn spawn_mic_test_bridge(
        &self,
        meter: Arc<std::sync::atomic::AtomicU32>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        warnings: Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let _ = thread::Builder::new()
            .name("nbspeak mic test bridge".to_string())
            .spawn(move || loop {
                thread::sleep(Duration::from_millis(40));
                let stopped = stop.load(Ordering::SeqCst);
                let db = f32::from_bits(meter.load(Ordering::Relaxed));
                let warning = warnings
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                app.update(move |s, tx| {
                    if s.mic_test_active {
                        if stopped {
                            s.mic_test_active = false;
                            s.mic_test_level = 0.0;
                        } else {
                            s.mic_test_level = level_from_dbfs(db);
                            if let Some(warning) = warning {
                                s.mic_test_error = Some(short_mic_test_error(&warning));
                            }
                        }
                    }
                    tx.instant();
                });
                if stopped {
                    break;
                }
            });
    }

    pub fn toggle_volume_panel(&mut self, user_id: &str) {
        if self.volume_panel_member.as_deref() == Some(user_id) {
            self.volume_panel_member = None;
        } else {
            self.volume_panel_member = Some(user_id.to_string());
        }
    }

    // ---------- 设置页 ----------

    pub fn open_settings(&mut self) {
        if self.page != Page::Main {
            return;
        }
        self.page = Page::Settings;
        self.close_menu();
        self.modal = None;
        self.settings_nickname = TextEdit::new(self.nickname.clone());
        self.settings_error = None;
        self.settings_status = None;
        self.input_device_select.close();
        self.output_device_select.close();
        if self.prefs_root.is_some() {
            self.refresh_audio_devices();
        }
        self.invalidate_polling();
    }

    pub fn back_to_main(&mut self) {
        if self.page != Page::Settings {
            return;
        }
        self.stop_mic_test();
        self.page = Page::Main;
        self.main_error = None;
        self.restart_polling();
        self.start_load_detail_current();
    }

    pub fn save_settings_nickname(&mut self) {
        if self.settings_saving {
            return;
        }
        let nickname = match validate_nickname(self.settings_nickname_text()) {
            Ok(name) => name,
            Err(message) => {
                self.settings_error = Some(message);
                return;
            }
        };
        self.settings_error = None;
        self.settings_status = None;
        self.settings_saving = true;
        let Some(app) = self.app_handle.clone() else {
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.patch_nickname(&nickname);
            app.update(move |s, tx| {
                s.apply_settings_nickname_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_settings_nickname_result(&mut self, result: Result<Profile, ApiError>) {
        self.settings_saving = false;
        match result {
            Ok(profile) => {
                let new_name = profile.nickname;
                self.nickname = new_name.clone();
                self.settings_nickname = TextEdit::new(new_name.clone());
                self.settings_status = Some("已保存".to_string());
                self.settings_error = None;
                if let (Some(store), Some(user_id), Some(token)) = (
                    self.identity_store.as_ref(),
                    self.user_id.clone(),
                    self.token.clone(),
                ) {
                    let _ = store.save(&StoredIdentity {
                        user_id,
                        nickname: new_name.clone(),
                        token,
                    });
                }
                if let Some(snapshot) = &mut self.snapshot {
                    if let Some(local) = snapshot.members.iter_mut().find(|m| m.is_local) {
                        local.name = new_name.clone();
                    }
                }
                if let Some(session) = &self.session {
                    session.set_local_name(new_name);
                }
            }
            Err(err) => {
                if err.is_unauthorized() {
                    self.handle_unauthorized();
                } else {
                    self.settings_error = Some(err.message());
                }
            }
        }
    }

    pub fn perform_reset_identity(&mut self) {
        self.modal = None;
        self.release_session_now();
        let Some(app) = self.app_handle.clone() else {
            self.finish_identity_reset();
            return;
        };
        let client = self.api();
        thread::spawn(move || {
            let result = client.delete_me();
            app.update(move |s, tx| {
                s.apply_delete_identity_result(result);
                tx.instant();
            });
        });
    }

    pub fn apply_delete_identity_result(&mut self, _result: Result<(), ApiError>) {
        self.finish_identity_reset();
    }

    fn finish_identity_reset(&mut self) {
        if let Some(store) = self.identity_store.as_ref() {
            let _ = store.clear();
        }
        self.release_session_now();
        self.clear_main_state();
        self.user_id = None;
        self.token = None;
        self.nickname.clear();
        self.identity_input = TextEdit::new("");
        self.identity_error = None;
        self.identity_submitting = false;
        self.settings_nickname = TextEdit::new("");
        self.settings_error = None;
        self.settings_saving = false;
        self.settings_status = None;
        self.member_volumes.clear();
        self.share_volumes.clear();
        self.master_volume = MASTER_VOLUME_DEFAULT;
        self.page = Page::IdentitySetup;
        self.invalidate_polling();
    }

    // ---------- 更新 / 关闭 ----------

    pub fn is_update_busy(&self) -> bool {
        self.update.is_busy()
    }

    pub fn can_check_update(&self) -> bool {
        self.page == Page::Settings
            && !self.update.is_busy()
            && !self.is_closing()
            && self.joining_channel_id.is_none()
            && self.session.is_none()
            && !self.mic_test_active
    }

    pub fn update_blocked_in_voice(&self) -> bool {
        self.page == Page::Settings && self.session.is_some()
    }

    pub fn apply_update_event(&mut self, event: UpdateEvent) -> bool {
        match event {
            UpdateEvent::UpToDate { latest } => {
                self.update = UpdateStatus::UpToDate { latest };
                false
            }
            UpdateEvent::Downloading { latest } => {
                self.update = UpdateStatus::Downloading { latest };
                false
            }
            UpdateEvent::Restarting { latest } => {
                self.update = UpdateStatus::Restarting { latest };
                true
            }
            UpdateEvent::Failed(message) => {
                self.update = UpdateStatus::Failed(message);
                false
            }
        }
    }

    /// 手动触发检查更新：仅设置页、无语音会话、非关闭/加入/更新中可用。
    pub fn start_update(&mut self) {
        if !self.can_check_update() {
            return;
        }
        let Some(app) = self.app_handle.clone() else {
            self.update = UpdateStatus::Failed("界面尚未就绪".to_string());
            return;
        };
        self.update = UpdateStatus::Checking;
        update::spawn_check_and_update(app);
    }

    pub fn is_closing(&self) -> bool {
        self.close_flow.is_closing()
    }
}

/// 测音启动错误归一为简短标签。
pub fn short_mic_test_error(text: &str) -> String {
    if text.contains("输出设备不可用") {
        "输出设备不可用".to_string()
    } else {
        short_warning(text)
    }
}

/// 把会话层的警告长文本归一为简短标签。
pub fn short_warning(text: &str) -> String {
    if text.contains("降噪不可用") {
        WARN_DENOISE_UNAVAILABLE.to_string()
    } else if text.contains("麦克风不可用") {
        WARN_MIC_UNAVAILABLE.to_string()
    } else if text.contains("输出设备不可用") {
        WARN_OUTPUT_UNAVAILABLE.to_string()
    } else if text.contains("重连中") {
        WARN_RECONNECTING.to_string()
    } else if let Some((head, _)) = text.split_once('（') {
        head.trim().to_string()
    } else {
        text.trim().to_string()
    }
}

pub fn level_from_dbfs(db: f32) -> f32 {
    if db.is_finite() {
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub fn dbfs_from_level(level: f32) -> f32 {
    let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    -60.0 + level * 60.0
}

/// 场景/测试辅助构造成员。
pub fn member(
    identity: &str,
    name: &str,
    is_local: bool,
    muted: bool,
    speaking: bool,
) -> Member {
    Member {
        identity: identity.to_string(),
        name: name.to_string(),
        is_local,
        muted,
        speaking,
    }
}

/// 场景/测试辅助构造房间快照。
pub fn snapshot(room: &str, connection: ConnectionState, members: Vec<Member>) -> RoomSnapshot {
    let mut snap = crate::session::snapshot::snapshot(&crate::session::snapshot::empty_state(room));
    snap.connection = connection;
    snap.members = members;
    snap
}

pub fn snapshot_with_quality(
    room: &str,
    connection: ConnectionState,
    quality: ConnectionQuality,
    members: Vec<Member>,
) -> RoomSnapshot {
    let mut snap = snapshot(room, connection, members);
    snap.connection_quality = quality;
    snap
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::runner::SessionEvent;
    use crate::session::screen_share::{LocalShareState, ShareInfo};

    fn identity_state() -> UiState {
        let mut s = UiState::default();
        s.apply_register_result(Ok(RegisteredIdentity {
            user_id: "u1".into(),
            nickname: "小明".into(),
            token: "token-1".into(),
        }));
        s
    }

    fn domain(id: &str, name: &str, owner: bool) -> DomainSummary {
        DomainSummary {
            domain_id: id.into(),
            name: name.into(),
            role: if owner { "owner" } else { "member" }.into(),
            is_owner: owner,
        }
    }

    fn detail_with_channels(owner: bool) -> DomainDetail {
        DomainDetail {
            domain_id: "d1".into(),
            name: "开黑基地".into(),
            role: if owner { "owner" } else { "member" }.into(),
            is_owner: owner,
            invite_code: owner.then(|| "INVITE123".to_string()),
            channels: vec![
                ChannelDetail {
                    channel_id: "c1".into(),
                    name: "大厅".into(),
                    position: 0,
                    participants: vec![crate::api::MemberInfo {
                        user_id: "u2".into(),
                        name: "阿强".into(),
                    }],
                },
                ChannelDetail {
                    channel_id: "c2".into(),
                    name: "二队".into(),
                    position: 1,
                    participants: Vec::new(),
                },
            ],
        }
    }

    fn main_state() -> UiState {
        let mut s = identity_state();
        s.page = Page::Main;
        s.domains = vec![domain("d1", "开黑基地", false), domain("d2", "nbspeak", true)];
        s.selected_domain_id = Some("d1".into());
        s.detail = Some(detail_with_channels(false));
        s
    }

    #[test]
    fn default_page_is_identity_setup_with_no_identity() {
        let s = UiState::default();
        assert_eq!(s.page, Page::IdentitySetup);
        assert!(s.user_id.is_none());
        assert!(s.token.is_none());
        assert!(!s.joining_channel_id.is_some());
    }

    #[test]
    fn register_result_saves_identity_and_enters_main() {
        let mut s = UiState::default();
        let store = std::sync::Arc::new(std::sync::Mutex::new(None::<StoredIdentity>));
        #[derive(Clone)]
        struct SharedStore(std::sync::Arc<std::sync::Mutex<Option<StoredIdentity>>>);
        impl IdentityStore for SharedStore {
            fn load(&self) -> Result<Option<StoredIdentity>, String> {
                Ok(self.0.lock().unwrap().clone())
            }
            fn save(&self, id: &StoredIdentity) -> Result<(), String> {
                *self.0.lock().unwrap() = Some(id.clone());
                Ok(())
            }
            fn clear(&self) -> Result<(), String> {
                *self.0.lock().unwrap() = None;
                Ok(())
            }
        }
        s.set_identity_store(Box::new(SharedStore(std::sync::Arc::clone(&store))));
        s.set_identity_input(" 小明 ");
        s.submit_identity();
        assert!(s.identity_submitting);
        s.apply_register_result(Ok(RegisteredIdentity {
            user_id: "u1".into(),
            nickname: "小明".into(),
            token: "tok".into(),
        }));
        assert_eq!(s.page, Page::Main);
        assert!(!s.identity_submitting);
        assert_eq!(s.user_id.as_deref(), Some("u1"));
        assert_eq!(s.nickname, "小明");
        assert_eq!(store.lock().unwrap().as_ref().unwrap().token, "tok");
    }

    #[test]
    fn invalid_identity_input_is_rejected_locally() {
        let mut s = UiState::default();
        s.set_identity_input("   ");
        s.submit_identity();
        assert!(!s.identity_submitting);
        assert_eq!(s.identity_error.as_deref(), Some("昵称不能为空"));
        s.set_identity_input("昵".repeat(25));
        s.submit_identity();
        assert!(s.identity_error.as_deref().unwrap().contains("24"));
    }

    #[test]
    fn domains_result_selects_first_domain_and_lists_only_own() {
        let mut s = identity_state();
        s.apply_domains_result(Ok(vec![domain("d1", "开黑基地", false)]));
        assert!(!s.domains_loading);
        assert_eq!(s.selected_domain_id.as_deref(), Some("d1"));
        assert!(s.detail_loading);
        s.apply_domain_detail_result("d1", Ok(detail_with_channels(false)));
        assert!(!s.detail_loading);
        assert_eq!(s.detail.as_ref().unwrap().channels.len(), 2);
    }

    #[test]
    fn avatar_char_uppercases_first_unicode_char() {
        assert_eq!(domain_avatar_char("nbspeak"), "N");
        assert_eq!(domain_avatar_char("开黑基地"), "开");
        assert_eq!(domain_avatar_char(""), "?");
    }

    #[test]
    fn domain_management_results_update_ui() {
        let mut s = main_state();
        // 创建频道
        s.open_create_channel("d1");
        s.apply_create_channel_result(Ok(ChannelInfo {
            channel_id: "c3".into(),
            name: "三队".into(),
            position: 2,
        }));
        assert!(s.detail.as_ref().unwrap().channels.iter().any(|c| c.channel_id == "c3"));
        // 重命名频道保持 id
        s.open_rename_channel("c1");
        s.apply_rename_channel_result(Ok(ChannelInfo {
            channel_id: "c1".into(),
            name: "主队".into(),
            position: 0,
        }));
        assert_eq!(s.detail.as_ref().unwrap().channels[0].name, "主队");
        // 重命名域更新头像与标题
        s.open_rename_domain("d1");
        s.apply_rename_domain_result(Ok(DomainSummary {
            domain_id: "d1".into(),
            name: "新域".into(),
            role: "member".into(),
            is_owner: false,
        }));
        assert_eq!(s.domains[0].name, "新域");
        assert_eq!(s.detail.as_ref().unwrap().name, "新域");
        // 轮换邀请码
        s.open_confirm(ConfirmAction::RotateInvite {
            domain_id: "d1".into(),
            name: "新域".into(),
        });
        s.apply_rotate_invite_result(Ok("NEWCODE".into()));
        assert_eq!(s.detail.as_ref().unwrap().invite_code.as_deref(), Some("NEWCODE"));
        // 删除频道
        s.open_confirm(ConfirmAction::DeleteChannel {
            channel_id: "c3".into(),
            name: "三队".into(),
        });
        s.apply_delete_channel_result("c3", Ok(()));
        assert!(!s.detail.as_ref().unwrap().channels.iter().any(|c| c.channel_id == "c3"));
    }

    #[test]
    fn delete_current_channel_clears_voice_state() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        assert!(s.is_joined());
        s.request_delete_channel("c1");
        s.apply_delete_channel_result("c1", Ok(()));
        assert!(!s.is_joined());
        assert!(s.snapshot.is_none());
        assert_eq!(s.master_volume, 100);
    }

    #[test]
    fn leaving_domain_removes_it_and_selects_remaining() {
        let mut s = main_state();
        s.request_leave_domain("d1");
        s.apply_remove_domain_result("d1", Ok(()));
        assert_eq!(s.domains.len(), 1);
        assert_eq!(s.selected_domain_id.as_deref(), Some("d2"));
        assert!(s.detail.is_none());
    }

    #[test]
    fn copy_operations_record_clipboard_and_feedback() {
        let mut s = main_state();
        s.copy_domain_name("d1");
        assert_eq!(s.last_copied.as_deref(), Some("开黑基地"));
        assert!(s.show_copied());
        assert!(s.menu.is_none());
        // 普通成员没有邀请码复制（但这里 detail 无 invite_code）
        s.copy_invite_code();
        assert_eq!(s.last_copied.as_deref(), Some("开黑基地"));
        // 域主可以复制邀请码
        s.detail = Some(detail_with_channels(true));
        s.copy_invite_code();
        assert_eq!(s.last_copied.as_deref(), Some("INVITE123"));
        s.copy_channel_name("c2");
        assert_eq!(s.last_copied.as_deref(), Some("二队"));
    }

    #[test]
    fn menu_is_mutually_exclusive_and_does_not_change_domain_or_join() {
        let mut s = main_state();
        s.open_domain_menu("d1");
        assert!(s.is_domain_menu_open("d1"));
        assert_eq!(s.selected_domain_id.as_deref(), Some("d1"));
        assert!(!s.is_joined());
        s.open_channel_menu("c1");
        assert!(!s.is_domain_menu_open("d1"));
        assert!(s.is_channel_menu_open("c1"));
        assert_eq!(s.selected_domain_id.as_deref(), Some("d1"));
        assert!(!s.is_joined());
        s.close_menu();
        assert!(s.menu.is_none());
    }

    #[test]
    fn modal_validation_rejects_blank_and_long_names() {
        let mut s = main_state();
        s.open_create_channel("d1");
        if let Some(ModalState::CreateChannel { name, .. }) = &mut s.modal {
            name.text = "   ".into();
        }
        s.submit_create_channel();
        assert!(s.modal.as_ref().unwrap().error().unwrap().contains("不能为空"));
        s.open_rename_domain("d1");
        if let Some(ModalState::RenameDomain { name, .. }) = &mut s.modal {
            name.text = "域".repeat(33);
        }
        s.submit_rename_domain();
        assert!(s.modal.as_ref().unwrap().error().unwrap().contains("32"));
        // 取消确认无变化
        s.request_rotate_invite("d1");
        s.close_modal();
        assert!(s.detail.as_ref().unwrap().invite_code.is_none());
    }

    #[test]
    fn unauthorized_clears_identity_session_and_returns_to_setup() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        s.set_identity_store(Box::new(crate::identity_store::MemoryIdentityStore::new()));
        s.handle_unauthorized();
        assert_eq!(s.page, Page::IdentitySetup);
        assert!(s.user_id.is_none());
        assert!(s.token.is_none());
        assert!(s.domains.is_empty());
        assert!(s.detail.is_none());
        assert!(s.session.is_none());
        assert!(s.snapshot.is_none());
        assert_eq!(s.identity_error.as_deref(), Some("本机身份已失效"));
        assert!(s.menu.is_none() && s.modal.is_none());
    }

    #[test]
    fn mic_test_stops_when_leaving_settings_and_cannot_start_in_voice() {
        let mut s = main_state();
        s.page = Page::Settings;
        s.mic_test_active = true;
        s.mic_test_level = 0.5;
        s.mic_test_error = Some("麦克风不可用".into());
        s.back_to_main();
        assert!(!s.mic_test_active);
        assert_eq!(s.mic_test_level, 0.0);
        assert!(s.mic_test_error.is_none());

        let mut s = main_state();
        s.page = Page::Settings;
        s.toggle_join_for_test("c1");
        s.start_mic_test();
        assert!(!s.mic_test_active, "语音中不得启动测音");
    }

    #[test]
    fn settings_open_and_back_preserve_domain_and_voice() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        s.open_settings();
        assert_eq!(s.page, Page::Settings);
        assert!(s.is_joined(), "打开设置不中断语音");
        assert_eq!(s.settings_nickname_text(), "小明");
        s.back_to_main();
        assert_eq!(s.page, Page::Main);
        assert!(s.is_joined());
        assert_eq!(s.selected_domain_id.as_deref(), Some("d1"));
    }

    #[test]
    fn settings_nickname_updates_everywhere_and_syncs_session() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        s.open_settings();
        s.set_settings_nickname(" 新昵称 ");
        s.settings_saving = true;
        s.apply_settings_nickname_result(Ok(Profile {
            user_id: "u1".into(),
            nickname: "新昵称".into(),
        }));
        assert_eq!(s.nickname, "新昵称");
        assert_eq!(s.settings_nickname_text(), "新昵称");
        assert_eq!(s.settings_status.as_deref(), Some("已保存"));
        let local = s.members().iter().find(|m| m.is_local).unwrap();
        assert_eq!(local.name, "新昵称");
        // 命令通道收到 SetLocalName（会话线程可能已因测试桩退出，此处仅验证不 panic）
        assert!(!s.settings_saving);
    }

    #[test]
    fn reset_identity_cancels_nothing_confirm_clears_local() {
        let mut s = main_state();
        s.request_reset_identity();
        assert!(matches!(s.modal, Some(ModalState::Confirm { action: ConfirmAction::ResetIdentity, .. })));
        s.apply_delete_identity_result(Ok(()));
        assert_eq!(s.page, Page::IdentitySetup);
        assert!(s.user_id.is_none());
        assert!(s.token.is_none());
        assert!(s.domains.is_empty());
        assert!(s.member_volumes.is_empty());
        assert_eq!(s.master_volume, 100);
    }

    #[test]
    fn join_voice_and_switch_channel_flow() {
        let mut s = main_state();
        s.session = Some(fake_session());
        s.apply_session_event(SessionEvent::Entered(snapshot(
            "c1",
            ConnectionState::Connected,
            vec![
                member("u1", "小明", true, false, false),
                member("u2", "阿强", false, false, false),
            ],
        )));
        assert!(s.is_joined());
        assert_eq!(s.joined_channel_id.as_deref(), Some("c1"));
        assert_eq!(s.members().len(), 2);
        // 语音中切到另一频道：先等待离开再进入（pending_join_channel）
        s.join_channel("c2");
        assert_eq!(s.joining_channel_id.as_deref(), Some("c2"));
        assert_eq!(s.pending_join_channel.as_deref(), Some("c2"));
        // 离开完成 → 触发目标进入（不会发网络请求直到真实会话线程）
        let ended = s.apply_session_event(SessionEvent::Ended(EndReason::Left));
        assert!(!ended, "切换频道不是最终结束");
        assert_eq!(s.joining_channel_id.as_deref(), Some("c2"));
    }

    #[test]
    fn join_disabled_while_joining() {
        let mut s = main_state();
        s.joining_channel_id = Some("c1".into());
        s.join_channel("c2");
        assert_eq!(s.joining_channel_id.as_deref(), Some("c1"));
    }

    #[test]
    fn leave_clears_voice_and_resets_master_volume() {
        let mut s = main_state();
        s.set_member_volume("u2", 40);
        s.set_master_volume(30);
        s.toggle_join_for_test("c1");
        assert!(s.is_joined());
        s.session = None;
        s.leave_voice();
        assert!(!s.is_joined());
        assert!(s.snapshot.is_none());
        assert_eq!(s.master_volume, 100);
        assert_eq!(s.member_volume("u2"), 40, "成员音量跨会话保留");
    }

    #[test]
    fn session_end_reason_and_unauthorized_paths() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        let ended = s.apply_session_event(SessionEvent::Ended(EndReason::TokenFailed(
            "无法连接".into(),
        )));
        assert!(ended);
        assert!(!s.is_joined());
        assert_eq!(s.ended_reason.as_deref(), Some("无法连接"));
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        s.apply_session_event(SessionEvent::Ended(EndReason::Unauthorized));
        assert_eq!(s.page, Page::IdentitySetup);
        assert!(s.token.is_none());
        assert_eq!(s.identity_error.as_deref(), Some("本机身份已失效"));
    }

    #[test]
    fn speaking_highlight_only_from_active_speakers_snapshot() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        assert!(!s.members().iter().any(|m| m.speaking));
        let mut snap = snapshot(
            "c1",
            ConnectionState::Connected,
            vec![
                member("u1", "小明", true, false, false),
                member("u2", "阿强", false, false, true),
            ],
        );
        snap.connection_quality = ConnectionQuality::Good;
        s.apply_session_event(SessionEvent::Snapshot(snap));
        assert!(s.members().iter().any(|m| m.name == "阿强" && m.speaking));
        assert_eq!(s.connection_quality(), ConnectionQuality::Good);
    }

    #[test]
    fn local_meter_level_drives_fill_without_server_events() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        let mut snap = snapshot(
            "c1",
            ConnectionState::Connected,
            vec![member("u1", "小明", true, false, false)],
        );
        snap.meter_db = dbfs_from_level(0.6);
        s.apply_snapshot(snap);
        assert!((s.level - 0.6).abs() < 1e-3);
        s.apply_muted(true);
        assert!(s.local_muted);
        assert_eq!(s.level, 0.0);
    }

    #[test]
    fn warnings_are_short_deduplicated_and_reconnect_derived() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");
        s.apply_session_event(SessionEvent::Warning(
            "降噪不可用：已回退为原始麦克风音频".into(),
        ));
        s.apply_session_event(SessionEvent::Warning("降噪不可用（详情）".into()));
        s.apply_session_event(SessionEvent::Warning("麦克风不可用（设备）".into()));
        let w = s.active_warnings();
        assert_eq!(w, vec![WARN_DENOISE_UNAVAILABLE.to_string(), WARN_MIC_UNAVAILABLE.to_string()]);
        let mut snap = snapshot("c1", ConnectionState::Reconnecting, vec![]);
        snap.connection_quality = ConnectionQuality::Poor;
        s.apply_snapshot(snap);
        assert!(s.is_reconnecting());
        assert_eq!(s.active_warnings().len(), 3);
        assert!(s.active_warnings().contains(&WARN_RECONNECTING.to_string()));
    }

    #[test]
    fn volume_settings_clamp_step_and_persist() {
        let mut s = main_state();
        s.set_master_volume(150);
        assert_eq!(s.master_volume, 100);
        s.set_master_volume(35);
        assert_eq!(s.master_volume, 35);
        s.set_member_volume("u2", 255);
        assert_eq!(s.member_volume("u2"), 200);
        let root = std::env::temp_dir().join(format!("nbspeak-state-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        s.set_prefs_root(root.clone());
        s.set_member_volume("u2", 40);
        let loaded = AudioPrefs::load(&root);
        assert_eq!(loaded.volume_for("u2"), 40);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_only_available_in_settings_without_voice() {
        let mut s = main_state();
        s.page = Page::Settings;
        assert!(s.can_check_update());
        s.toggle_join_for_test("c1");
        assert!(!s.can_check_update());
        assert!(s.update_blocked_in_voice());
        s.apply_update_event(UpdateEvent::Failed("网络不可用".into()));
        assert_eq!(s.update, UpdateStatus::Failed("网络不可用".into()));
    }

    #[test]
    fn detail_failure_keeps_existing_page_and_allows_retry() {
        let mut s = main_state();
        s.apply_domain_detail_result("d1", Err(ApiError::Network("网络不可用".into())));
        assert_eq!(s.selected_domain_id.as_deref(), Some("d1"));
        assert_eq!(s.detail.as_ref().unwrap().channels.len(), 2, "失败保留已有频道");
        assert_eq!(s.main_error.as_deref(), Some("网络不可用"));
        assert!(!s.detail_loading);
        s.apply_domain_detail_result("d1", Ok(detail_with_channels(false)));
        assert!(s.main_error.is_none(), "重试成功清除错误");
        assert_eq!(s.detail.as_ref().unwrap().channels.len(), 2);
    }

    #[test]
    fn polling_only_on_main_page() {
        let mut s = main_state();
        s.poll_tick();
        assert_eq!(s.poll_requests, 1);
        s.open_settings();
        s.poll_tick();
        assert_eq!(s.poll_requests, 1, "设置页停止轮询");
        s.back_to_main();
        s.apply_domain_detail_result("d1", Ok(detail_with_channels(false)));
        s.poll_tick();
        assert_eq!(s.poll_requests, 2);
        // 语音中仍刷新详情（用于其他频道成员）
        s.toggle_join_for_test("c1");
        s.poll_tick();
        assert_eq!(s.poll_requests, 3);
    }

    fn share_info(stream_id: &str, publisher_id: &str, name: &str) -> ShareInfo {
        ShareInfo {
            stream_id: stream_id.into(),
            publisher_id: publisher_id.into(),
            publisher_name: name.into(),
            source_title: "屏幕".into(),
            has_audio: true,
            started_at_ms: 1,
        }
    }

    #[test]
    fn screen_share_state_transitions_start_stop_watch_switch_fail_retry() {
        let mut s = main_state();
        s.toggle_join_for_test("c1");

        // 来源选择器：注入来源、选择、系统声音开关、确认开始共享
        s.open_share_picker();
        s.apply_share_sources_result(Ok(vec![
            crate::capture::ScreenSourceEntry {
                id: "display:1".into(),
                title: "显示器 1".into(),
                kind: crate::capture::SourceKind::Monitor,
                handle: None,
            },
            crate::capture::ScreenSourceEntry {
                id: "window:9".into(),
                title: "窗口".into(),
                kind: crate::capture::SourceKind::Window,
                handle: Some(9),
            },
        ]));
        assert!(s.share_picker.as_ref().unwrap().with_audio);
        s.select_share_source("window:9");
        s.toggle_share_with_audio();
        assert!(!s.share_picker.as_ref().unwrap().with_audio);
        s.confirm_share_picker();
        assert!(s.share_picker.is_none(), "确认后关闭来源选择器");

        // 本机共享状态与停止
        s.apply_session_event(SessionEvent::ScreenShare(ScreenShareSnapshot {
            shares: vec![],
            local_share: Some(LocalShareState {
                stream_id: "s-local".into(),
                source_title: "窗口".into(),
                has_audio: false,
                system_audio_available: false,
                started_at_ms: 1,
            }),
            watch: None,
        }));
        assert!(s.is_sharing_local());
        s.stop_sharing();
        assert!(!s.is_sharing_local());

        // 多共享列表、选择观看、切换目标、停止观看
        let a = share_info("s1", "u2", "阿强");
        let b = share_info("s2", "u3", "小美");
        s.apply_session_event(SessionEvent::ScreenShare(ScreenShareSnapshot {
            shares: vec![a.clone(), b.clone()],
            local_share: None,
            watch: None,
        }));
        assert_eq!(s.screen_share.shares.len(), 2);
        s.toggle_watch_share("s1");
        assert_eq!(
            s.screen_share.watch.as_ref().unwrap().stream_id,
            "s1"
        );
        assert!(s.is_share_view());
        s.toggle_watch_share("s2");
        assert_eq!(
            s.screen_share.watch.as_ref().unwrap().stream_id,
            "s2"
        );
        s.apply_session_event(SessionEvent::ScreenShare(ScreenShareSnapshot {
            shares: vec![a.clone(), b.clone()],
            local_share: None,
            watch: Some(WatchState {
                stream_id: "s2".into(),
                publisher_id: "u3".into(),
                publisher_name: "小美".into(),
                phase: WatchPhase::Connected,
                system_audio_available: true,
            }),
        }));
        assert_eq!(s.watching_share().unwrap().phase, WatchPhase::Connected);
        s.stop_watching();
        assert!(s.screen_share.watch.is_none());
        assert!(!s.is_share_view());

        // 观看失败：退出扩展观看状态，保留失败条目供重试
        s.toggle_watch_share("s1");
        s.apply_session_event(SessionEvent::ScreenShare(ScreenShareSnapshot {
            shares: vec![a.clone(), b.clone()],
            local_share: None,
            watch: Some(WatchState {
                stream_id: "s1".into(),
                publisher_id: "u2".into(),
                publisher_name: "阿强".into(),
                phase: WatchPhase::Failed("连接失败".into()),
                system_audio_available: true,
            }),
        }));
        assert!(s.screen_share.watch.is_none());
        assert_eq!(s.share_failed_stream.as_deref(), Some("s1"));
        assert_eq!(s.share_failed_message.as_deref(), Some("连接失败"));
        s.retry_watch();
        assert_eq!(
            s.screen_share.watch.as_ref().unwrap().stream_id,
            "s1"
        );
        assert!(s.share_failed_stream.is_none());
        assert_eq!(s.watching_share().unwrap().phase, WatchPhase::Connecting);

        // 共享列表清空后失败状态一并清理
        s.apply_session_event(SessionEvent::ScreenShare(ScreenShareSnapshot::default()));
        assert!(s.share_failed_stream.is_none());

        // 共享音量按共享者独立并持久化
        let root = std::env::temp_dir().join(format!(
            "nbspeak-state-share-volume-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        s.set_prefs_root(root.clone());
        s.set_share_volume("u2", 40);
        s.set_share_volume("u3", 180);
        assert_eq!(s.share_volume("u2"), 40);
        assert_eq!(s.share_volume("u3"), 180);
        let prefs = AudioPrefs::load(&root);
        assert_eq!(prefs.share_volume_for("u2"), 40);
        assert_eq!(prefs.share_volume_for("u3"), 180);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
impl UiState {
    /// 测试辅助：构造一个无 AppHandle 的“已加入”状态（不启动真实会话线程）。
    pub(crate) fn toggle_join_for_test(&mut self, channel_id: &str) {
        let mut snap = snapshot(
            channel_id,
            ConnectionState::Connected,
            vec![
                member("u1", "小明", true, false, false),
                member("u2", "阿强", false, false, false),
            ],
        );
        snap.connection_quality = ConnectionQuality::Excellent;
        self.apply_snapshot(snap);
        self.session = Some(fake_session());
    }
}

pub(crate) fn fake_session() -> SessionHandle {
    SessionHandle::try_spawn(SessionOptions::new(
        "http://127.0.0.1:1",
        "test-channel",
        "test-token",
    ))
    .expect("启动会话线程")
}
