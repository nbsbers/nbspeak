# Proposal

## Why

当前客户端每次加入都要手填昵称，服务端每次签发随机成员身份且允许任意房间名，无法稳定回答“谁是谁”，也缺少类似 Discord 的域与语音频道组织方式。需要补上设备身份与域/频道模型，同时把主界面做成 Discord 风格的双栏常驻页面、支持频道内成员单独调音量，并让权限体系和后续账号体系可以平滑扩展，而不提前实现未来的邮箱验证码或复杂角色功能。

## What Changes

- 新增设备身份：首次使用设置昵称，服务端创建稳定 `user_id` 并签发设备凭证；之后客户端保存凭证，加入频道时以 Bearer 凭证鉴权，昵称由服务端用户资料提供。
- **BREAKING**：`POST /token` 改为必须携带 `Authorization: Bearer <token>` 且请求体只接 `{ "channel_id": "..." }`，不再兼容旧版 `{ "room", "nickname" }` 匿名请求。
- 新增域（类似 Discord 服务器）与语音频道体系：用户可创建域、通过邀请码加入域、在已加入的域中查看频道并进入语音；域主可重命名/删除域、创建/重置邀请码、创建/改名/删除语音频道；普通成员可退出域；复制操作写入系统剪贴板。
- 域头像与频道提供三点图标菜单（不使用右键）：点击三点图标根据当前用户角色展示可用操作（域主管理项、成员操作项）；删除、退出、重置邀请码等需二次确认，权限仍由服务端强制校验。
- 客户端界面保持简洁：不显示说明性段落、副标题教程或操作手册式文案，只保留必要标签、当前值、简短状态/错误与操作控件，通过高亮、禁用、图标、菜单和确认弹层等 UI/UX 约定表达交互。
- 引入集中式权限判断层，当前只有 `owner` / `member` 两类角色，权限按 `ViewDomain`、`JoinVoice`、`ManageChannels`、`ManageDomain`、`ManageInvite` 校验，为后续自定义角色和频道级权限留出扩展点。
- 客户端主页面改为双栏常驻页面：左侧窄栏显示一列域头像（域首字母大写），右侧展示当前域全部语音频道及所有频道内成员；双击频道即加入语音且停留在当前主页面，不跳转新页面。
- 主页面右侧底部提供高控制栏：显示自己的昵称、用蜂窝信号条图标和颜色表示的 LiveKit 连接质量、带头戴耳机图标的整体音量滑块、普通麦克风/斜杠麦克风静音键及其右侧横向电平小条，以及离开按钮（退出图标）。
- 新增设置页：可修改昵称、调节麦克风噪声门限并查看本机电平、手动检查更新、重置本机身份；打开设置页不中断当前语音会话，返回主页面保留当前域和频道状态。
- 支持“我对某个成员”的单独音量调节（0%–200%，默认 100%，仅影响该成员的全部音频），按 `user_id` 保存在客户端本地，切换频道和重启后保留；整体输出音量作用于全部远端混音，混音削波规则保持不变。
- 语音频道使用不可变 `channel_id` 作为 LiveKit 房间名；频道在线成员直接复用 LiveKit RoomService 查询，连接质量直接复用 LiveKit `ConnectionQuality`，不在服务端或客户端自建在线/质量状态。
- 服务端新增 SQLite 持久化（SQLx + 纯 SQL 迁移）、`DATA_DIR` 配置和轻量限流；部署增加 `/var/lib/nbspeak/data` 可写卷。
- 仅为后续邮箱验证码/账密体系预留可扩展性：`users` 保留可空 `email`/`email_verified_at`/`username`/`password_hash` 列，凭证统一存于 `auth_tokens` 表；本次不实现验证码表、邮件发送、邮箱接口或邮箱 UI。

## Capabilities

### New Capabilities

- `identity/device-identity`: 设备身份的创建、保存、查询、修改昵称、撤销与鉴权，以及稳定 `user_id` 和可扩展凭证模型。
- `voice/domain-channels`: 域、邀请码成员关系、域/频道管理、退出域、集中式权限校验和基于 LiveKit 的频道在线成员展示；包含客户端双栏主页与域/频道三点菜单。
- `client/settings`: 设置页的进入与返回、昵称修改、麦克风门限与电平、手动检查更新、本机身份重置。
- `client/ui`: 客户端各页面的简洁界面与 UI/UX 表达约定，禁止说明性/手册式文案。

### Modified Capabilities

- `voice/token-issuance`: `/token` 改为 Bearer 身份鉴权与 `channel_id` 授权签发，移除匿名加入和每次随机身份。
- `voice/room-session`: 单页常驻主界面的身份路由、双击加入频道、底部控制栏、静音/离开/重连与连接质量展示。
- `voice/playback-mixing`: 新增主页面整体输出音量控制与按 `user_id` 本地持久化的成员单独音量，并保持混音/削波契约。
- `voice/mic-transmission`: 麦克风图标填充电平、噪声门限与降噪/麦克风提示迁移到设置页/主页面提示区，行为保持不变。

## Impact

- 服务端：`crates/nbspeak-server` 新增 SQLx/SQLite、迁移文件、身份/权限/域/频道模块与 HTTP 路由；`config.rs` 增加 `DATA_DIR`；启动时执行数据库迁移。
- 客户端：`crates/nbspeak-client` 调整 `ui` 为身份设置页 + 双栏主页面 + 设置页（移除独立房间页），调整 `session/token_client.rs`、`session/runner.rs`、`session/snapshot.rs`、播放混音器与 `playback_link.rs`（成员/整体增益、连接质量）、新增本机凭证/设置存储模块，并更新 UI 场景与测试。
- 部署：`deploy/nbspeak-server.container` 增加可写数据卷；阿里云主机需同步四元组配置并创建数据目录。
- 规格与测试：新增 `identity/device-identity`、`voice/domain-channels`、`client/settings`、`client/ui` 规格，更新 `voice/token-issuance`、`voice/room-session`、`voice/playback-mixing`、`voice/mic-transmission`；旧版客户端将无法再调用 `/token`。
