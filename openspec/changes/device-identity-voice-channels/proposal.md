# Proposal

## Why

当前客户端每次加入都要手填昵称，服务端每次签发随机成员身份且允许任意房间名，无法稳定回答“谁是谁”，也缺少类似 Discord 的域与语音频道组织方式。需要补上设备身份与域/频道模型，同时让权限体系和后续账号体系可以平滑扩展，而不提前实现未来的邮箱验证码或复杂角色功能。

## What Changes

- 新增设备身份：首次使用设置昵称，服务端创建稳定 `user_id` 并签发设备凭证；之后客户端保存凭证，加入房间时以 Bearer 凭证鉴权，昵称由服务端用户资料提供。
- **BREAKING**：`POST /token` 改为必须携带 `Authorization: Bearer <token>` 且请求体只接 `{ "channel_id": "..." }`，不再兼容旧版 `{ "room", "nickname" }` 匿名请求。
- 新增域（类似 Discord 服务器）与语音频道体系：用户可创建域、通过邀请码加入域、在已加入的域中查看频道并进入语音；域主可创建、改名、删除语音频道。
- 引入集中式权限判断层，当前只有 `owner` / `member` 两类角色，权限按 `ViewDomain`、`JoinVoice`、`ManageChannels`、`ManageDomain` 校验，为后续自定义角色和频道级权限留出扩展点。
- 语音频道使用不可变 `channel_id` 作为 LiveKit 房间名；频道在线成员直接复用 LiveKit RoomService 查询，不在服务端自建在线状态。
- 客户端改为身份设置页、域/频道主页和房间页三段流程；离开房间返回原域的频道列表，身份失效（401）时清理本机凭证并提示重新设置。
- 服务端新增 SQLite 持久化（SQLx + 纯 SQL 迁移）、`DATA_DIR` 配置和轻量限流；部署增加 `/var/lib/nbspeak/data` 可写卷。
- 仅为后续邮箱验证码/账密体系预留可扩展性：`users` 保留可空 `email`/`email_verified_at`/`username`/`password_hash` 列，凭证统一存于 `auth_tokens` 表；本次不实现验证码表、邮件发送、邮箱接口或邮箱 UI。

## Capabilities

### New Capabilities

- `identity/device-identity`: 设备身份的创建、保存、查询、撤销与鉴权，以及稳定 `user_id` 和可扩展凭证模型。
- `voice/domain-channels`: 域、邀请码成员关系、语音频道管理、集中式权限校验和基于 LiveKit 的频道在线成员展示。

### Modified Capabilities

- `voice/token-issuance`: `/token` 改为 Bearer 身份鉴权与 `channel_id` 授权签发，移除匿名加入和每次随机身份。
- `voice/room-session`: 加入页改为身份设置与域/频道浏览流程，离开房间返回原域频道页，增加身份失效和频道级错误处理。

## Impact

- 服务端：`crates/nbspeak-server` 新增 SQLx/SQLite、迁移文件、身份/权限/域/频道模块与 HTTP 路由；`config.rs` 增加 `DATA_DIR`；启动时执行数据库迁移。
- 客户端：`crates/nbspeak-client` 调整 `ui` 状态与页面、`session/token_client.rs`、`session/runner.rs`、新增本机凭证存储模块，并更新 UI 场景与测试。
- 部署：`deploy/nbspeak-server.container` 增加可写数据卷；阿里云主机需同步四元组配置并创建数据目录。
- 规格与测试：新增 `identity/device-identity`、`voice/domain-channels` 规格，更新 `voice/token-issuance`、`voice/room-session`；旧版客户端将无法再调用 `/token`。
