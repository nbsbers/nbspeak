//! UI 状态与纯更新逻辑。
//!
//! 本模块不依赖 Rune 运行时：所有字段更新、校验、快照应用、警告集合、门限、
//! 静音与电平调整都是可直接单元测试的确定性方法。视图层只读取 [`UiState`]。
//!
//! 表单字段使用 [`rune::TextEdit`] 作为唯一事实来源（`.text: String`），
//! 这样 `TextInput::on_edit` 可以直接借用字段而不需要在两处同步字符串。

use rune::{AppHandle, TextEdit};

use crate::session::runner::{SessionEvent, SessionHandle};
use crate::session::snapshot::{ConnectionState, Member, RoomSnapshot};
use crate::ui::close_flow::CloseFlow;
use crate::update::{self, UpdateEvent, UpdateStatus};

/// token 服务地址开发默认值。
pub const DEFAULT_TOKEN_URL: &str = "http://127.0.0.1:8787";

/// 内置 token 服务地址（加入页不显示输入框）：
/// 运行时环境变量 `NBSPEAK_TOKEN_URL` > 编译期注入的 `NBSPEAK_TOKEN_URL`（发布构建）> [`DEFAULT_TOKEN_URL`]。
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
/// 房间名最小长度（去除首尾空白后，按 Unicode 标量计数）。
pub const ROOM_MIN_LEN: usize = 1;
/// 房间名最大长度（与服务端 `MAX_ROOM_LEN` 一致）。
pub const ROOM_MAX_LEN: usize = 32;
/// 昵称最小长度（去除首尾空白后，按 Unicode 标量计数）。
pub const NICKNAME_MIN_LEN: usize = 1;
/// 昵称最大长度（与服务端 `MAX_NICKNAME_LEN` 一致）。
pub const NICKNAME_MAX_LEN: usize = 24;

/// 噪声门限下限（dBFS）。
pub const THRESHOLD_MIN: i32 = -60;
/// 噪声门限上限（dBFS）。
pub const THRESHOLD_MAX: i32 = -20;
/// 噪声门限滑块步长（dBFS）。
pub const THRESHOLD_STEP: i32 = 1;
/// 噪声门限默认值（dBFS）。
pub const THRESHOLD_DEFAULT: i32 = -40;

pub use crate::session::notices::{
    WARN_DENOISE_UNAVAILABLE, WARN_MIC_UNAVAILABLE, WARN_OUTPUT_UNAVAILABLE, WARN_RECONNECTING,
};

/// 当前页面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    /// 加入页。
    #[default]
    Join,
    /// 房间页。
    Room,
}

/// 表单字段标识（用于字段级错误定位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    TokenUrl,
    Room,
    Nickname,
}

impl Field {
    /// 全部字段（固定顺序）。
    pub const ALL: [Field; 3] = [Field::TokenUrl, Field::Room, Field::Nickname];
}

/// 加入页字段错误（每字段最多一条可读中文提示）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FieldErrors {
    pub token_url: Option<String>,
    pub room: Option<String>,
    pub nickname: Option<String>,
}

impl FieldErrors {
    /// 是否没有任何字段错误。
    pub fn is_empty(&self) -> bool {
        self.token_url.is_none() && self.room.is_none() && self.nickname.is_none()
    }

    /// 读取某个字段的错误。
    pub fn get(&self, field: Field) -> Option<&str> {
        match field {
            Field::TokenUrl => self.token_url.as_deref(),
            Field::Room => self.room.as_deref(),
            Field::Nickname => self.nickname.as_deref(),
        }
    }

    fn set(&mut self, field: Field, error: Option<String>) {
        match field {
            Field::TokenUrl => self.token_url = error,
            Field::Room => self.room = error,
            Field::Nickname => self.nickname = error,
        }
    }

    /// 清空全部字段错误。
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// 校验通过、已裁剪首尾空白的加入请求（6.3 会话接线直接消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinRequest {
    /// 裁剪后的 token 服务地址（如 `http://127.0.0.1:8787`）。
    pub token_base: String,
    /// 裁剪后的房间名。
    pub room: String,
    /// 裁剪后的昵称。
    pub nickname: String,
}

/// 校验 token 服务地址：裁剪首尾空白后必须是能解析、协议为 http/https 且带主机名的 URL。
pub fn validate_token_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请填写 token 服务地址".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "token 服务地址需为合法的 http:// 或 https:// URL".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("token 服务地址只支持 http:// 或 https://".to_string()),
    }
    if parsed.host_str().map(str::is_empty).unwrap_or(true) {
        return Err("token 服务地址缺少主机名".to_string());
    }
    Ok(trimmed.to_string())
}

/// 校验房间名：裁剪首尾空白后按 Unicode 标量计数，长度 1–32。
pub fn validate_room(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len < ROOM_MIN_LEN {
        return Err("房间名不能为空".to_string());
    }
    if len > ROOM_MAX_LEN {
        return Err(format!("房间名不能超过 {ROOM_MAX_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

/// 校验昵称：裁剪首尾空白后按 Unicode 标量计数，长度 1–24。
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

/// 整个 UI 的状态。
pub struct UiState {
    /// 当前页面（默认加入页）。
    pub page: Page,
    /// token 服务地址（内置，不在加入页显示）。
    pub token_url: TextEdit,
    /// 房间名输入框内容。
    pub room: TextEdit,
    /// 昵称输入框内容。
    pub nickname: TextEdit,
    /// 最近一次提交校验产生的字段错误。
    pub errors: FieldErrors,
    /// 是否正在加入中（禁用加入按钮）。
    pub joining: bool,
    /// 最近一次会话快照（加入房间后由会话层推送）。
    pub snapshot: Option<RoomSnapshot>,
    /// 本机噪声门限（dBFS，范围 [`THRESHOLD_MIN`]..=[`THRESHOLD_MAX`]，默认 -40）。
    pub threshold: i32,
    /// 本机麦克风是否静音（控制按钮显示“已静音”）。
    pub local_muted: bool,
    /// 本机实时电平（0.0..=1.0，供电平表显示）。
    pub level: f32,
    /// 警告集合（降噪/麦克风/输出设备不可用等，可同时多条；重连中由快照派生）。
    pub warnings: Vec<String>,
    /// 最近一次会话 Ended 的原因（下次进入加入页时展示）。
    pub ended_reason: Option<String>,
    /// 当前会话句柄（存在即会话活动）。
    pub session: Option<SessionHandle>,
    /// Rune 应用句柄（桥接线程经 `AppHandle::update` 回写状态）。
    pub app_handle: Option<AppHandle<UiState>>,
    /// 关闭窗口时的延迟关闭状态机。
    pub close_flow: CloseFlow,
    /// 手动一键更新状态（不自动检查）。
    pub update: UpdateStatus,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            page: Page::Join,
            token_url: TextEdit::new(default_token_url()),
            room: TextEdit::new(""),
            nickname: TextEdit::new(""),
            errors: FieldErrors::default(),
            joining: false,
            snapshot: None,
            threshold: THRESHOLD_DEFAULT,
            local_muted: false,
            level: 0.0,
            warnings: Vec::new(),
            ended_reason: None,
            session: None,
            app_handle: None,
            close_flow: CloseFlow::default(),
            update: UpdateStatus::default(),
        }
    }
}

impl UiState {
    // ---------- 表单字段 ----------

    /// token 服务地址输入框当前文本。
    pub fn token_url_text(&self) -> &str {
        &self.token_url.text
    }

    /// 房间名输入框当前文本。
    pub fn room_text(&self) -> &str {
        &self.room.text
    }

    /// 昵称输入框当前文本。
    pub fn nickname_text(&self) -> &str {
        &self.nickname.text
    }

    /// 程序化设置 token 服务地址（替换编辑缓冲并清空光标）。
    pub fn set_token_url(&mut self, value: impl Into<String>) {
        self.token_url = TextEdit::new(value);
    }

    /// 程序化设置房间名。
    pub fn set_room(&mut self, value: impl Into<String>) {
        self.room = TextEdit::new(value);
    }

    /// 程序化设置昵称。
    pub fn set_nickname(&mut self, value: impl Into<String>) {
        self.nickname = TextEdit::new(value);
    }

    /// 校验整个表单：全部通过返回裁剪后的 [`JoinRequest`]，否则返回字段错误。
    pub fn validate(&self) -> Result<JoinRequest, FieldErrors> {
        let mut errors = FieldErrors::default();
        let token_base = match validate_token_url(self.token_url_text()) {
            Ok(v) => Some(v),
            Err(e) => {
                errors.token_url = Some(e);
                None
            }
        };
        let room = match validate_room(self.room_text()) {
            Ok(v) => Some(v),
            Err(e) => {
                errors.room = Some(e);
                None
            }
        };
        let nickname = match validate_nickname(self.nickname_text()) {
            Ok(v) => Some(v),
            Err(e) => {
                errors.nickname = Some(e);
                None
            }
        };
        match (token_base, room, nickname) {
            (Some(token_base), Some(room), Some(nickname)) => {
                Ok(JoinRequest { token_base, room, nickname })
            }
            _ => Err(errors),
        }
    }

    /// 提交加入：本地校验不通过时只写入字段错误、保持非加入中并返回 `None`
    ///（绝不发起请求）；通过时清空错误、置 `joining = true` 并返回裁剪后的请求。
    ///
    /// 6.3 的会话接线在收到 `Some(req)` 后启动会话线程（`SessionHandle`）；
    /// 失败/结束时通过 [`Self::cancel_joining`] / [`Self::end_session`] 回写。
    pub fn submit(&mut self) -> Option<JoinRequest> {
        if self.joining {
            return None;
        }
        match self.validate() {
            Ok(req) => {
                self.errors.clear();
                self.joining = true;
                Some(req)
            }
            Err(errors) => {
                self.errors = errors;
                self.joining = false;
                None
            }
        }
    }

    /// 结束“加入中”状态（6.3：会话启动失败或 Ended 时调用）。
    pub fn cancel_joining(&mut self) {
        self.joining = false;
    }

    /// 设置“加入中”状态。
    pub fn set_joining(&mut self, joining: bool) {
        self.joining = joining;
    }

    /// 某个字段被编辑后：仅当该字段已显示错误时重新校验，修正后立即消除提示。
    pub fn revalidate_field(&mut self, field: Field) {
        if self.errors.get(field).is_none() {
            return;
        }
        let result = match field {
            Field::TokenUrl => validate_token_url(self.token_url_text()).map(|_| ()),
            Field::Room => validate_room(self.room_text()).map(|_| ()),
            Field::Nickname => validate_nickname(self.nickname_text()).map(|_| ()),
        };
        self.errors.set(field, result.err());
    }

    /// token 服务地址输入变化后的回调。
    pub fn on_token_url_edited(&mut self) {
        self.revalidate_field(Field::TokenUrl);
    }

    /// 房间名输入变化后的回调。
    pub fn on_room_edited(&mut self) {
        self.revalidate_field(Field::Room);
    }

    /// 昵称输入变化后的回调。
    pub fn on_nickname_edited(&mut self) {
        self.revalidate_field(Field::Nickname);
    }

    // ---------- 页面与会话快照 ----------

    /// 直接切换页面。
    pub fn set_page(&mut self, page: Page) {
        self.page = page;
    }

    /// 应用房间快照：更新最近快照，离开加入中状态并显示房间页。
    ///
    /// 同时同步本机状态：`meter_db`（dBFS）经 [`level_from_dbfs`] 换算为 0..=1 电平，
    /// 快照中 `is_local` 成员的静音标记同步到本机静音开关。6.3 会话接线只需把
    /// `SessionEvent::Entered` / `Snapshot` 喂给本方法即可。
    pub fn apply_snapshot(&mut self, snapshot: RoomSnapshot) {
        self.level = level_from_dbfs(snapshot.meter_db);
        if let Some(local) = snapshot.members.iter().find(|m| m.is_local) {
            self.local_muted = local.muted;
        }
        self.snapshot = Some(snapshot);
        self.page = Page::Room;
        self.joining = false;
        self.ended_reason = None;
    }

    /// 当前最近一次快照（不存在时 `None`）。
    pub fn snapshot(&self) -> Option<&RoomSnapshot> {
        self.snapshot.as_ref()
    }

    /// 当前是否处于重连中。
    pub fn is_reconnecting(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.connection == ConnectionState::Reconnecting)
    }

    /// 当前快照的成员列表（无快照时为空）。
    pub fn members(&self) -> &[Member] {
        self.snapshot.as_ref().map(|s| s.members.as_slice()).unwrap_or(&[])
    }

    /// 主动离开房间：清空房间态并回到加入页（保留门限与表单输入）。
    pub fn leave_room(&mut self) {
        self.page = Page::Join;
        self.snapshot = None;
        self.joining = false;
        self.local_muted = false;
        self.level = 0.0;
        self.warnings.clear();
    }

    /// 会话结束：回到加入页并记录最近一次 Ended 原因。
    pub fn end_session(&mut self, reason: impl Into<String>) {
        self.leave_room();
        self.ended_reason = Some(reason.into());
    }

    // ---------- 警告集合 ----------

    /// 添加一条警告（去重；空白警告忽略）。
    pub fn set_warning(&mut self, warning: impl Into<String>) {
        let warning = warning.into();
        if !warning.trim().is_empty() && !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    /// 替换整个警告集合（去重）。
    pub fn set_warnings(&mut self, warnings: impl IntoIterator<Item = String>) {
        self.warnings.clear();
        for w in warnings {
            self.set_warning(w);
        }
    }

    /// 移除一条警告。
    pub fn remove_warning(&mut self, warning: &str) {
        self.warnings.retain(|w| w != warning);
    }

    /// 清空全部警告。
    pub fn clear_warnings(&mut self) {
        self.warnings.clear();
    }

    /// 当前应显示的警告：显式警告集合 + 重连中自动派生警告（去重，保持顺序）。
    pub fn active_warnings(&self) -> Vec<String> {
        let mut out = self.warnings.clone();
        if self.is_reconnecting() {
            let reconnect = WARN_RECONNECTING.to_string();
            if !out.contains(&reconnect) {
                out.push(reconnect);
            }
        }
        out
    }

    // ---------- 本机门限 / 静音 / 电平 ----------

    /// 设置本机门限并夹取到 [-60, -20] dBFS。
    pub fn set_threshold(&mut self, value: i32) -> i32 {
        self.threshold = value.clamp(THRESHOLD_MIN, THRESHOLD_MAX);
        self.threshold
    }

    /// 按步长（[`THRESHOLD_STEP`]）增减门限并夹取边界。
    pub fn adjust_threshold(&mut self, steps: i32) -> i32 {
        self.set_threshold(self.threshold.saturating_add(steps.saturating_mul(THRESHOLD_STEP)))
    }

    /// 切换本机静音，返回切换后的静音状态。
    pub fn toggle_muted(&mut self) -> bool {
        self.local_muted = !self.local_muted;
        self.local_muted
    }

    /// 设置本机静音状态。
    pub fn set_muted(&mut self, muted: bool) {
        self.local_muted = muted;
    }

    /// 设置本机实时电平：夹取到 0.0..=1.0，NaN/无穷归零。
    pub fn set_level(&mut self, level: f32) {
        self.level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    }

    // ---------- 会话接线 ----------

    /// 是否正在关闭窗口清理会话（期间禁止加入/离开）。
    pub fn is_closing(&self) -> bool {
        self.close_flow.is_closing()
    }

    // ---------- 手动一键更新 ----------

    /// 是否正在检查/下载/重启（期间禁用加入与重复更新）。
    pub fn is_update_busy(&self) -> bool {
        self.update.is_busy()
    }

    /// 应用更新线程事件；返回 true 表示应关闭窗口以应用更新。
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

    /// 手动触发“一键更新”：仅加入页空闲时可触发，有新版本则下载并重启应用。
    pub fn start_update(&mut self) {
        if self.update.is_busy()
            || self.joining
            || self.is_closing()
            || self.page != Page::Join
            || self.session.is_some()
        {
            return;
        }
        let Some(app) = self.app_handle.clone() else {
            self.update = UpdateStatus::Failed("界面尚未就绪，无法更新".to_string());
            return;
        };
        self.update = UpdateStatus::Checking;
        update::spawn_check_and_update(app);
    }

    /// 提交加入并启动会话：校验通过 → 进入加入中 → 启动会话线程与事件桥接。
    pub fn submit_and_start(&mut self) {
        if self.close_flow.is_closing() || self.update.is_busy() {
            return;
        }
        let Some(request) = self.submit() else {
            return;
        };
        match SessionHandle::try_spawn(request.token_base, request.room, request.nickname) {
            Ok(mut handle) => {
                let events = handle.take_events();
                self.session = Some(handle);
                self.joining = true;
                if let (Some(app), Some(events)) = (self.app_handle.clone(), events) {
                    super::flow::spawn_session_bridge(events, app);
                }
            }
            Err(err) => {
                self.cancel_joining();
                self.end_session(format!("启动会话失败：{err}"));
            }
        }
    }

    /// 应用一条会话事件；返回 true 表示收到 Ended（会话已结束）。
    pub fn apply_session_event(&mut self, event: SessionEvent) -> bool {
        match event {
            SessionEvent::Entered(snapshot) | SessionEvent::Snapshot(snapshot) => {
                self.apply_snapshot(snapshot);
                false
            }
            SessionEvent::Warning(text) => {
                self.set_warning(text);
                false
            }
            SessionEvent::Ended(reason) => {
                self.session = None;
                self.end_session(super::flow::end_reason_text(&reason));
                true
            }
        }
    }

    /// 门限滑块：写状态并直接更新会话门限原子量（下一帧生效）。
    pub fn apply_threshold(&mut self, value: i32) {
        let clamped = self.set_threshold(value);
        if let Some(session) = &self.session {
            session.set_threshold_db(clamped);
        }
    }

    /// 静音控件：立即写原子量并发送命令，同时更新 UI 显示。
    pub fn toggle_muted_with_session(&mut self) -> bool {
        let next = !self.local_muted;
        self.apply_muted(next);
        next
    }

    /// 设置静音并同步会话（立即写原子量 + 发命令）。
    pub fn apply_muted(&mut self, muted: bool) {
        if let Some(session) = &self.session {
            session.set_muted(muted);
        }
        self.set_muted(muted);
    }

    /// 离开按钮：通知会话离开（等待 Ended 返回加入页）；无会话时直接回加入页。
    pub fn leave_with_session(&mut self) {
        if self.close_flow.is_closing() {
            return;
        }
        if let Some(session) = &self.session {
            let _ = session.leave();
        } else {
            self.leave_room();
        }
    }
}

// ---------- 场景构造（`--scene` 与测试共用） ----------

/// 构造一个成员（测试与场景共用）。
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

/// 构造一个房间快照（测试与场景共用）。
///
/// 从会话层的空状态快照出发只覆盖稳定字段（room/connection/members），
/// 这样快照结构新增字段（例如电平）时这里无需同步改动。
pub fn snapshot(room: &str, connection: ConnectionState, members: Vec<Member>) -> RoomSnapshot {
    let mut snap = crate::session::snapshot::snapshot(&crate::session::snapshot::empty_state(room));
    snap.connection = connection;
    snap.members = members;
    snap
}

/// 把会话层电平读数（dBFS，-60..=0 有效，更低/静音视为 0）换算为 0.0..=1.0 的电平表读数。
///
/// 6.3 会话接线可用它把采集侧的电平写进 [`UiState::set_level`]。
pub fn level_from_dbfs(db: f32) -> f32 {
    if db.is_finite() { ((db + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 }
}

/// 把 0.0..=1.0 的电平表读数换算回 dBFS（测试与场景构造使用）。
pub fn dbfs_from_level(level: f32) -> f32 {
    let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    -60.0 + level * 60.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room_members() -> Vec<Member> {
        vec![
            member("local-1", "小明", true, false, false),
            member("remote-1", "阿强", false, false, false),
            member("remote-2", "小美", false, true, false),
        ]
    }

    fn connected_snapshot() -> RoomSnapshot {
        snapshot("开黑一队", ConnectionState::Connected, room_members())
    }

    // ================= 加入页状态 =================

    #[test]
    fn ui_join_defaults() {
        let s = UiState::default();
        assert_eq!(s.page, Page::Join);
        assert_eq!(s.token_url_text(), "http://127.0.0.1:8787");
        assert_eq!(s.room_text(), "");
        assert_eq!(s.nickname_text(), "");
        assert!(s.errors.is_empty());
        assert!(!s.joining);
        assert!(s.snapshot.is_none());
        assert_eq!(s.ended_reason, None);
    }

    #[test]
    fn ui_join_blank_inputs_are_rejected_with_field_errors() {
        let mut s = UiState::default();
        s.set_room("   ");
        s.set_nickname("\t\n");
        let req = s.submit();
        assert!(req.is_none(), "空白输入不得提交");
        assert!(!s.joining, "校验失败不得进入加入中");
        assert_eq!(s.errors.token_url, None);
        assert_eq!(s.errors.room.as_deref(), Some("房间名不能为空"));
        assert_eq!(s.errors.nickname.as_deref(), Some("昵称不能为空"));
    }

    #[test]
    fn ui_join_invalid_url_is_rejected() {
        for bad in [
            "",
            "   ",
            "not-a-url",
            "example.com",
            "ftp://example.com",
            "ws://127.0.0.1:7880",
            "http://",
            "https://",
        ] {
            let err = validate_token_url(bad).expect_err(&format!("必须拒绝 URL: {bad:?}"));
            assert!(
                err.contains("token 服务地址"),
                "错误提示应指向 token 服务地址字段：{err}"
            );
        }
        for good in [
            "http://127.0.0.1:8787",
            "https://voice.example.com",
            "https://voice.example.com:8443/base?x=1",
            "  http://127.0.0.1:8787  ",
        ] {
            assert!(validate_token_url(good).is_ok(), "必须接受 URL: {good:?}");
        }
        assert_eq!(
            validate_token_url("  http://127.0.0.1:8787  ").unwrap(),
            "http://127.0.0.1:8787"
        );
    }

    #[test]
    fn ui_join_overlong_room_33_chars_is_rejected() {
        let mut s = UiState::default();
        s.set_nickname("小明");
        s.set_room("a".repeat(33));
        assert!(s.submit().is_none());
        assert_eq!(s.errors.room.as_deref(), Some("房间名不能超过 32 个字符"));
        assert!(!s.joining);

        // 边界：32 个 Unicode 标量（多字节字符按标量计数）合法
        s.set_room("房".repeat(32));
        assert!(validate_room(&"房".repeat(32)).is_ok());
        let req = s.submit().expect("32 字符房间名必须通过");
        assert_eq!(req.room.chars().count(), 32);
        assert!(s.errors.is_empty());
        assert!(s.joining);

        // 33 个多字节字符同样超长
        assert!(validate_room(&"房".repeat(33)).is_err());
    }

    #[test]
    fn ui_join_overlong_nickname_25_chars_is_rejected() {
        let mut s = UiState::default();
        s.set_room("开黑一队");
        s.set_nickname("昵".repeat(25));
        assert!(s.submit().is_none());
        assert_eq!(s.errors.nickname.as_deref(), Some("昵称不能超过 24 个字符"));
        assert!(!s.joining);

        // 边界：24 个字符（含多字节）合法
        s.set_nickname("昵".repeat(24));
        let req = s.submit().expect("24 字符昵称必须通过");
        assert_eq!(req.nickname.chars().count(), 24);
        assert!(s.errors.is_empty());
        assert!(s.joining);
        assert!(validate_nickname(&"a".repeat(25)).is_err());
    }

    #[test]
    fn ui_join_trims_whitespace_before_submit() {
        let mut s = UiState::default();
        s.set_token_url("  http://127.0.0.1:8787  ");
        s.set_room("  开黑一队  ");
        s.set_nickname("\t 小明 \n");
        let req = s.submit().expect("裁剪后合法，必须通过");
        assert_eq!(
            req,
            JoinRequest {
                token_base: "http://127.0.0.1:8787".to_string(),
                room: "开黑一队".to_string(),
                nickname: "小明".to_string(),
            }
        );
        assert!(s.joining, "校验通过后进入加入中");
        assert!(s.errors.is_empty());
    }

    #[test]
    fn ui_join_joining_disables_resubmit() {
        let mut s = UiState::default();
        s.set_room("开黑一队");
        s.set_nickname("小明");
        assert!(s.submit().is_some());
        assert!(s.joining);
        assert!(s.submit().is_none(), "加入中不得重复提交");
        s.cancel_joining();
        assert!(!s.joining);
        assert!(s.submit().is_some(), "取消加入中后可以再次提交");
    }

    #[test]
    fn ui_join_field_error_clears_after_fix() {
        let mut s = UiState::default();
        s.set_token_url("ftp://bad");
        s.set_room("");
        s.set_nickname("");
        assert!(s.submit().is_none());
        assert!(s.errors.token_url.is_some());
        assert!(s.errors.room.is_some());
        assert!(s.errors.nickname.is_some());

        s.set_room("开黑一队");
        s.on_room_edited();
        assert_eq!(s.errors.room, None, "修正后的字段错误应消失");
        assert!(s.errors.nickname.is_some(), "其他字段错误保留");

        s.set_nickname("小明");
        s.on_nickname_edited();
        assert_eq!(s.errors.nickname, None);

        s.set_token_url("http://127.0.0.1:8787");
        s.on_token_url_edited();
        assert!(s.errors.is_empty());
        assert!(s.submit().is_some());
    }

    #[test]
    fn ui_join_editing_before_first_submit_shows_no_errors() {
        let mut s = UiState::default();
        s.set_room("x");
        s.on_room_edited();
        assert!(s.errors.is_empty(), "未提交前编辑不应打扰用户");
    }

    #[test]
    fn ui_join_end_session_records_reason() {
        let mut s = UiState::default();
        s.apply_snapshot(connected_snapshot());
        s.set_muted(true);
        s.set_level(0.8);
        s.set_warning(WARN_DENOISE_UNAVAILABLE);
        s.end_session("连接超时");
        assert_eq!(s.page, Page::Join);
        assert!(s.snapshot.is_none());
        assert!(!s.local_muted);
        assert_eq!(s.level, 0.0);
        assert!(s.warnings.is_empty());
        assert_eq!(s.ended_reason.as_deref(), Some("连接超时"));
        assert_eq!(s.threshold, THRESHOLD_DEFAULT, "门限作为本机偏好保留");
    }

    // ================= 房间页状态 =================

    #[test]
    fn ui_room_apply_snapshot_switches_page_and_tracks_members() {
        let mut s = UiState::default();
        s.set_joining(true);
        s.apply_snapshot(connected_snapshot());
        assert_eq!(s.page, Page::Room);
        assert!(!s.joining);
        assert_eq!(s.members().len(), 3);
        assert_eq!(s.members()[0].name, "小明");
        assert!(s.members()[0].is_local);

        // 成员增加
        let mut members = room_members();
        members.push(member("remote-3", "大壮", false, false, false));
        s.apply_snapshot(snapshot("开黑一队", ConnectionState::Connected, members));
        assert_eq!(s.members().len(), 4);
        assert_eq!(s.members()[3].name, "大壮");

        // 成员删除
        let members: Vec<Member> = s
            .members()
            .iter()
            .filter(|m| m.identity != "remote-2")
            .cloned()
            .collect();
        s.apply_snapshot(snapshot("开黑一队", ConnectionState::Connected, members));
        assert_eq!(s.members().len(), 3);
        assert!(s.members().iter().all(|m| m.name != "小美"));
    }

    #[test]
    fn ui_room_snapshot_carries_mute_and_speaking_flags() {
        let snap = snapshot(
            "开黑一队",
            ConnectionState::Connected,
            vec![
                member("local-1", "小明", true, true, false),
                member("remote-1", "阿强", false, false, true),
            ],
        );
        let mut s = UiState::default();
        s.apply_snapshot(snap);
        assert!(s.members()[0].muted, "本机静音标记来自快照");
        assert!(s.members()[1].speaking, "说话高亮标记来自快照");
        assert!(!s.members()[1].muted);
    }

    #[test]
    fn ui_room_reconnecting_derives_warning_and_keeps_members() {
        let mut s = UiState::default();
        s.apply_snapshot(connected_snapshot());
        assert!(!s.is_reconnecting());
        assert!(s.active_warnings().is_empty());

        let mut snap = connected_snapshot();
        snap.connection = ConnectionState::Reconnecting;
        s.apply_snapshot(snap);
        assert!(s.is_reconnecting());
        assert_eq!(s.members().len(), 3, "重连中保留成员列表");
        let warnings = s.active_warnings();
        assert_eq!(warnings, vec![WARN_RECONNECTING.to_string()]);
        assert!(warnings[0].contains("重连中"));

        // 重连成功：自动派生的警告消失
        s.apply_snapshot(connected_snapshot());
        assert!(!s.is_reconnecting());
        assert!(s.active_warnings().is_empty());
    }

    #[test]
    fn ui_room_warnings_can_coexist_and_dedup() {
        let mut s = UiState::default();
        s.apply_snapshot(connected_snapshot());
        s.set_warning(WARN_DENOISE_UNAVAILABLE);
        s.set_warning(WARN_MIC_UNAVAILABLE);
        s.set_warning(WARN_OUTPUT_UNAVAILABLE);
        s.set_warning(WARN_DENOISE_UNAVAILABLE); // 重复忽略
        s.set_warning("   "); // 空白忽略
        let w = s.active_warnings();
        assert_eq!(w.len(), 3, "多条警告可同时显示且去重");
        assert_eq!(w[0], WARN_DENOISE_UNAVAILABLE);
        assert_eq!(w[1], WARN_MIC_UNAVAILABLE);
        assert_eq!(w[2], WARN_OUTPUT_UNAVAILABLE);
        assert!(w[0].contains("降噪不可用"));
        assert!(w[1].contains("麦克风不可用"));
        assert!(w[2].contains("输出设备不可用"));

        // 重连警告与显式警告并存
        let mut snap = connected_snapshot();
        snap.connection = ConnectionState::Reconnecting;
        s.apply_snapshot(snap);
        assert_eq!(s.active_warnings().len(), 4);
        assert!(s.active_warnings().contains(&WARN_RECONNECTING.to_string()));

        s.remove_warning(WARN_MIC_UNAVAILABLE);
        assert_eq!(s.warnings.len(), 2);
        s.clear_warnings();
        assert_eq!(s.active_warnings(), vec![WARN_RECONNECTING.to_string()]);

        s.set_warnings(vec!["A".into(), "B".into(), "A".into()]);
        assert_eq!(s.warnings, vec!["A".to_string(), "B".to_string()]);
    }

    #[test]
    fn ui_room_threshold_range_and_step() {
        assert_eq!(THRESHOLD_MIN, -60);
        assert_eq!(THRESHOLD_MAX, -20);
        assert_eq!(THRESHOLD_STEP, 1);
        assert_eq!(THRESHOLD_DEFAULT, -40);

        let mut s = UiState::default();
        assert_eq!(s.threshold, -40);

        assert_eq!(s.set_threshold(-100), -60, "低于下限夹取到 -60");
        assert_eq!(s.set_threshold(0), -20, "高于上限夹取到 -20");
        assert_eq!(s.set_threshold(-33), -33, "范围内原样接受");
        assert_eq!(s.adjust_threshold(5), -28, "每步 1 dBFS");
        assert_eq!(s.adjust_threshold(-1), -29);
        assert_eq!(s.adjust_threshold(100), -20, "步进不越过上限");
        assert_eq!(s.adjust_threshold(-1000), -60, "步进不越过下限");
    }

    #[test]
    fn ui_room_mute_toggle() {
        let mut s = UiState::default();
        assert!(!s.local_muted);
        assert!(s.toggle_muted());
        assert!(s.local_muted);
        assert!(!s.toggle_muted());
        assert!(!s.local_muted);
        s.set_muted(true);
        assert!(s.local_muted);
    }

    #[test]
    fn ui_room_level_is_clamped() {
        let mut s = UiState::default();
        assert_eq!(s.level, 0.0);
        s.set_level(0.42);
        assert_eq!(s.level, 0.42);
        s.set_level(-3.0);
        assert_eq!(s.level, 0.0);
        s.set_level(9.0);
        assert_eq!(s.level, 1.0);
        s.set_level(f32::NAN);
        assert_eq!(s.level, 0.0);
        s.set_level(f32::INFINITY);
        assert_eq!(s.level, 0.0);
    }

    #[test]
    fn ui_room_snapshot_syncs_mute_and_meter_level() {
        let mut s = UiState::default();
        let mut snap = snapshot(
            "开黑一队",
            ConnectionState::Connected,
            vec![
                member("local-1", "小明", true, true, false),
                member("remote-1", "阿强", false, false, false),
            ],
        );
        snap.meter_db = dbfs_from_level(0.72); // -16.8 dBFS
        s.apply_snapshot(snap);
        assert!(s.local_muted, "快照中本机静音标记同步到本机静音状态");
        assert!((s.level - 0.72).abs() < 1e-4, "快照 meter_db 换算为 0..=1 电平：{}", s.level);

        // 电平换算辅助：0.72 ↔ -16.8 dBFS
        assert!((dbfs_from_level(0.72) + 16.8).abs() < 1e-4);
        assert!((level_from_dbfs(dbfs_from_level(0.72)) - 0.72).abs() < 1e-4);
        assert_eq!(level_from_dbfs(-120.0), 0.0);
        assert_eq!(level_from_dbfs(-60.0), 0.0);
        assert_eq!(level_from_dbfs(0.0), 1.0);
        assert_eq!(level_from_dbfs(f32::NAN), 0.0);

        // 静音快照（默认 -120 dBFS）：本机静音同步为 false，电平归零
        let quiet = snapshot(
            "开黑一队",
            ConnectionState::Connected,
            vec![member("local-1", "小明", true, false, false)],
        );
        s.apply_snapshot(quiet);
        assert!(!s.local_muted);
        assert_eq!(s.level, 0.0);
    }

    #[test]
    fn ui_room_leave_clears_room_state() {
        let mut s = UiState::default();
        s.apply_snapshot(connected_snapshot());
        s.set_muted(true);
        s.set_level(0.7);
        s.set_warning(WARN_MIC_UNAVAILABLE);
        s.set_threshold(-30);
        s.leave_room();
        assert_eq!(s.page, Page::Join);
        assert!(s.snapshot.is_none());
        assert!(s.members().is_empty());
        assert!(!s.local_muted);
        assert_eq!(s.level, 0.0);
        assert!(s.warnings.is_empty());
        assert_eq!(s.threshold, -30, "门限本机偏好保留");
        assert_eq!(s.ended_reason, None, "主动离开不写 Ended 原因");
    }
}
