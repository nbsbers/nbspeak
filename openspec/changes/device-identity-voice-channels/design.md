# Design

## Context

当前状态与约束（动机见 `proposal.md`）：

- 服务端只有无状态的 `/token` 与更新分发路由，没有数据库和用户资料；客户端每次加入填写昵称，服务端每次生成随机 LiveKit identity。
- 客户端与服务端都是 Rust；服务端使用 axum + 当前线程 Tokio runtime；客户端使用 Rune 窗口 + 独立会话线程 + HTTP 客户端。
- 现有需求：不兼容旧版客户端；权限体系要可扩展；LiveKit 已经提供的在线状态、重连、静音、说话高亮、房间生命周期等能力直接复用；只为邮箱验证码/账密体系保留扩展性，不提前建表或接口。
- 客户端更新为手动一键更新，客户端与服务端版本独立；本次是不兼容 API 变更，服务端与新版客户端必须配套发布。

## Goals / Non-Goals

**Goals:**

- 用设备身份建立稳定 `user_id` 与昵称，所有后续登录方式共用同一用户标识和不透明凭证协议。
- 提供域、邀请码成员关系、语音频道管理、集中式权限校验和 LiveKit 在线成员展示。
- SQLite 持久化采用 SQLx + 纯 SQL 迁移，启动自动迁移、失败快速退出。
- 把权限规则、鉴权凭证解析和客户端凭证存储做成可扩展边界，后续加自定义角色、频道权限、账号密码或邮箱验证码时不需要重写房间与频道主流程。

**Non-Goals:**

- 不实现邮箱验证码、邮件发送、邮箱输入 UI、账号密码注册登录；不创建未来验证码表或占位接口。
- 不实现自定义角色、频道级权限覆盖、踢人/禁言/成员列表、退域、转让域主、删除域、文字频道、好友、频道拖拽排序。
- 不自建在线状态表、WebSocket 控制面、房间生命周期管理；这些复用 LiveKit。
- 不支持旧版客户端；不做 HTTP→HTTPS 升级（仍未备案/无域名）。

## Decisions

### 1. 数据库访问与迁移：SQLx 0.9 + 纯 SQL 迁移，不用 ORM

- 使用 `sqlx = { version = "0.9", default-features = false, features = ["runtime-tokio", "sqlite", "migrate"] }`（实现时以 `Cargo.lock` 锁定的当前稳定版本为准）。
- 迁移文件放在 `crates/nbspeak-server/migrations/`，文件名采用 `<版本>_<描述>.sql`，由 `sqlx::migrate!("./migrations")` 在编译时嵌入二进制，启动时在绑定端口前执行。
- 不使用 `query!` 编译期检查宏，使用运行时 `sqlx::query` / `query_as` + `#[derive(FromRow)]`，避免 CI 与 Windows 本地构建依赖数据库或 `.sqlx` 缓存。
- 连接配置：`SqliteConnectOptions::new().filename(...).create_if_missing(true).journal_mode(Wal).busy_timeout(5s).foreign_keys(true)`；连接池最大连接数 4–5。测试使用各自临时数据库文件，不使用共享 `sqlite::memory:`。
- 迁移只增不改：已发布迁移文件禁止修改；后续邮箱验证码表以新迁移文件添加。
- 备选：`rusqlite` + `rusqlite_migration` 依赖更少但同步，在异步 axum 中需要 `Mutex` + `spawn_blocking` 或额外线程；SeaORM/Diesel 对当前少量表和简单查询过重，增加依赖树、编译时间与实体/查询理解成本。

### 2. 初始 schema 与后续扩展点

初始迁移包含：

```text
users
  user_id TEXT PRIMARY KEY
  nickname TEXT NOT NULL
  email TEXT NULL                          -- 预留，不实现邮箱功能
  email_verified_at INTEGER NULL           -- 预留
  username TEXT NULL                       -- 预留账密
  password_hash TEXT NULL                  -- 预留账密
  created_at INTEGER NOT NULL
  updated_at INTEGER NOT NULL
  disabled_at INTEGER NULL

auth_tokens
  token_hash TEXT PRIMARY KEY
  user_id TEXT NOT NULL REFERENCES users(user_id) ON DELETE CASCADE
  kind TEXT NOT NULL CHECK (kind IN ('device', 'session'))
  created_at INTEGER NOT NULL
  expires_at INTEGER NULL
  last_used_at INTEGER NULL
  revoked_at INTEGER NULL

domains
  domain_id TEXT PRIMARY KEY
  name TEXT NOT NULL
  invite_code TEXT NOT NULL UNIQUE
  created_at INTEGER NOT NULL
  updated_at INTEGER NOT NULL

domain_members
  domain_id TEXT NOT NULL REFERENCES domains(domain_id) ON DELETE CASCADE
  user_id TEXT NOT NULL REFERENCES users(user_id) ON DELETE CASCADE
  role TEXT NOT NULL CHECK (role IN ('owner', 'member'))
  joined_at INTEGER NOT NULL
  PRIMARY KEY (domain_id, user_id)

voice_channels
  channel_id TEXT PRIMARY KEY
  domain_id TEXT NOT NULL REFERENCES domains(domain_id) ON DELETE CASCADE
  name TEXT NOT NULL
  position INTEGER NOT NULL
  created_at INTEGER NOT NULL
  updated_at INTEGER NOT NULL
  UNIQUE (domain_id, name)
```

索引与约束：

- `CREATE UNIQUE INDEX users_email_unique ON users(email) WHERE email IS NOT NULL`
- `CREATE UNIQUE INDEX users_username_unique ON users(username) WHERE username IS NOT NULL`
- `CREATE UNIQUE INDEX domain_one_owner ON domain_members(domain_id) WHERE role = 'owner'`
- `CREATE INDEX auth_tokens_user_id_idx ON auth_tokens(user_id)`
- `CREATE INDEX domain_members_user_id_idx ON domain_members(user_id)`
- `CREATE INDEX voice_channels_domain_position_idx ON voice_channels(domain_id, position)`

设计说明：

- `users` 与凭证分离：`user_id` 永久不变，设备、未来密码登录、邮箱验证码登录都只是 `auth_tokens` 中不同 `kind` 的凭证。
- 现在只签发 `kind = 'device'`，设备凭证 `expires_at = NULL`；未来 `kind = 'session'` 可带过期时间。`auth_tokens` 统一查哈希、校验 `revoked_at` 与可选 `expires_at`。
- `domain_members.role` 是当前唯一角色来源，不再同时维护 `domains.owner_id`；通过部分唯一索引保证每个域最多一个 owner。
- 未来新增邮箱验证码表/自定义角色表/频道权限覆盖表均为增量迁移；现有列不删除、不重命名。

### 3. 服务端模块与鉴权边界

在 `crates/nbspeak-server/src/` 增加模块（具体文件名实现时可微调）：

- `db.rs`：打开连接池、设置 PRAGMA、执行迁移、提供 `Db` 状态。
- `identity.rs`：生成 UUID `user_id`、生成 256-bit 随机凭证（Base64URL 无填充，约 43 字符）、SHA-256 哈希、解析 Bearer 为 `AuthUser { user_id, nickname }`、昵称/邮箱规范化辅助函数（邮箱本 change 只存不写）。
- `permissions.rs`：集中权限定义与校验。
- `domains.rs`：域、邀请码、频道 CRUD。
- `presence.rs`：基于 `livekit_api::services::room::RoomClient` 查询频道在线成员。
- `http.rs`：路由、请求体校验、统一 `{"error": "..."}` 错误响应。
- `config.rs`：增加 `data_dir: PathBuf` 与 `DEFAULT_DATA_DIR = "data"`。

鉴权流程：

```text
HTTP Authorization: Bearer <raw_token>
  -> sha256(raw_token) 查 auth_tokens
  -> 检查 revoked_at/expires_at
  -> 关联 users 检查 disabled_at
  -> AuthUser { user_id, nickname, token_hash }
```

- 所有受保护路由统一从请求头提取 Bearer，缺失/无效/禁用返回 401；不回显原始 token 或哈希。
- `user_id` 用 UUID v4；原始凭证只出现在注册响应中一次，DB 只存哈希；日志不打印 Authorization、请求体中的凭证或邀请码之外的敏感内容。
- 错误状态约定：400 非法 JSON/字段校验；401 未认证/凭证无效；403 已认证但无权限；404 目标不存在或不可见；409 唯一约束冲突（重复频道名）；429 限流；500 内部错误（不回显细节）。

### 4. 集中式权限模型

`permissions.rs` 定义：

```text
enum Permission {
    ViewDomain,
    JoinVoice,
    ManageChannels,
    ManageDomain,
}

enum Role { Owner, Member }

fn permissions_for(role: Role) -> PermissionSet
fn require_domain_permission(db, user_id, domain_id, permission) -> Result<DomainAccess, AuthzError>
```

当前角色权限映射：

| Permission | Member | Owner |
|---|---:|---:|
| `ViewDomain` | 是 | 是 |
| `JoinVoice` | 是 | 是 |
| `ManageChannels` | 否 | 是 |
| `ManageDomain` | 否 | 是 |

约束：

- HTTP handler、`/token`、域详情、频道管理都只能通过权限函数授权，禁止在 handler 中直接比较 owner/role。
- `/token` 是进入语音的唯一授权入口：先按 `channel_id` 找到频道及其 `domain_id`（不存在返回 404），再检查 `JoinVoice`（非成员 403），通过后只按 `channel_id` 签发 LiveKit 房间令牌。
- 后续扩展自定义角色时新增 `domain_roles` / 成员多角色表，扩展 `permissions_for` 与查询实现；频道级权限覆盖新增 `channel_permission_overrides` 表，在 `require_domain_permission` 增加 channel 维度；`/token` 代码路径无需改结构。
- 踢人/静音等成员管理未来直接调用 LiveKit RoomService 原生接口，不在服务端维护第二份在线状态。

### 5. 域、邀请码与频道规则

- 域：`POST /domains` 在一个事务内插入 `domains` 与 owner 成员关系；名称 trim 后按 Unicode 标量计数 1–32；生成 128-bit 随机邀请码（Base64URL 或 Base32，唯一索引保证不重复，碰撞时重试）。
- 邀请码：固定每域一个，域主在域详情中可见；普通成员详情不返回该字段；加入接口对已是成员的用户幂等返回成功，不新增行。首版不做重置邀请码。
- 加入：`POST /domains/join { invite_code }` 查找域，使用 `INSERT OR IGNORE` 写入 member 关系后返回域摘要；无效邀请码返回 400/404 通用文案，防止枚举。
- 频道：创建/改名/删除均先通过 `require_domain_permission(..., ManageChannels)`；创建时在同一事务里计算 `MAX(position)+1` 并插入；唯一约束冲突映射为 409；改名只更新 `name`、保持 `channel_id`；删除先删数据库行，再 best-effort 调用 LiveKit `RoomClient::delete_room(channel_id)` 断开在线成员，LiveKit 失败不影响删除结果。
- 不存在/不可见资源统一返回 404，无权限返回 403。

### 6. LiveKit 复用与在线成员

- 直接复用 `livekit-api` 默认 feature 中的 `RoomClient::with_api_key(host, api_key, api_secret)`；将 `LIVEKIT_URL` 的 `ws://` 前缀转为 `http://`、`wss://` 转为 `https://` 后作为 RoomService 地址。`LIVEKIT_API_KEY` / `LIVEKIT_API_SECRET` 只在服务端使用，仍不输出日志。
- 频道 `channel_id` 即 LiveKit room 名：进入频道时 LiveKit 在首个参与者加入时自动创建房间，最后一人离开后按 LiveKit 默认超时回收；服务端不调用 `create_room`，不保存房间状态。
- `GET /domains/{domain_id}`：先查频道列表，随后用 `RoomClient::list_rooms(channel_ids)` 找出活跃房间，再对活跃房间调用 `list_participants` 获取 `identity`（即 `user_id`）与 `name`（即昵称）。LiveKit 调用设置短超时（约 2 秒），任何失败都降级为对应频道空参与者列表，不让域详情失败。
- 频道被删除时 `delete_room(channel_id)` 为 best-effort；当前在线成员会被断开，客户端回到域频道页并显示原因。
- 客户端的静音、说话高亮、重连、播放/采集与房间清理逻辑保持不变，只改加入凭据与目标房间来源。

### 7. 客户端页面、状态与凭证存储

页面状态从 `Page::{Join, Room}` 扩展为：

```text
Page::IdentitySetup   首次启动/身份失效后设置昵称
Page::Home            域与频道主页
Page::Room            现有语音房间页
```

- `UiState` 新增 `identity: IdentityState`、`home: HomeState` 以及当前域/频道显示名；`UiState::default()` 构造“无身份、空主页”状态，保证 `--snap`/单元测试不读取真实系统凭据；真实应用在 `main.rs` 的 `init` 中注入凭证存储并加载本地身份。
- 本机存储通过 trait 抽象（例如 `IdentityStore::load/save/clear`）：
  - 凭证保存到 Windows 凭据管理器（通过 `windows-sys` 调用 `CredWriteW`/`CredReadW`/`CredDeleteW`，target 固定如 `nbspeak/device-token`）；或实现 DPAPI 加密文件，但二选一后封装在同一 trait 后。
  - `user_id`、`nickname` 保存为非敏感资料文件（`%LOCALAPPDATA%\nbspeak\profile.json`）。
  - 写入顺序为先资料后凭证；加载时两者缺一或解析失败视为无身份并清理残留，避免半状态。
  - 测试使用内存假实现；日志、错误信息与更新产物中不得出现原始凭证。
- 首次设置昵称调用 `POST /identity/register`；成功后写入本地并进入 `Home`；提交期间禁用按钮并显示状态，失败显示可读错误可重试。
- `Home` 加载域列表并选择当前域：显示域列表、创建域、邀请码加入、频道列表与在线成员；owner 额外显示邀请码与创建/改名/删除频道操作。主页使用后台工作线程 + `AppHandle::update` 桥接更新状态，每 3 秒拉取当前域详情；进入 `Room` 或关闭应用时停止定时刷新并立即刷新一次离开后的状态。
- `Page::Room` 单独保存当前域名与频道名显示在标题中；`RoomSnapshot.room` 仍是 LiveKit room 名（即 `channel_id` UUID），不直接作为 UI 标题显示。
- `SessionHandle::spawn/try_spawn` 与 `token_client::fetch_token` 改为接收 `credential` 与 `channel_id`，移除 `nickname` 参数；`TokenClientError` 增加 `Unauthorized`（401）以便身份失效分支，403/404 映射为可读的“无权限/频道不存在”类错误。
- 客户端 HTTP 层统一添加 `Authorization: Bearer <token>`；域/频道请求与 token 请求复用同一后端基址。
- 身份失效（注册之外的受保护请求收到 401）：清除本地凭证与资料，清空主页/房间状态，进入 `IdentitySetup` 并显示“本机身份已失效”提示；不自动静默重建身份。
- 场景更新：移除 `join-*`，新增身份设置与主页场景（如 `identity-setup`、`home-empty`、`home-channels`、`home-owner`），保留并适配现有 5 个房间场景；`SCENES` 与 `ui/mod.rs` 测试同步更新。

### 8. 部署与配置

- 服务端新增 `DATA_DIR` 配置，开发默认值为当前工作目录下的 `data`；生产在 `/etc/nbspeak/server.env` 设置 `DATA_DIR=/var/lib/nbspeak/data`。
- `deploy/nbspeak-server.container` 增加 `Volume=/var/lib/nbspeak/data:/var/lib/nbspeak/data`（可读写）；host 上创建 `/var/lib/nbspeak/data`。
- 由于 `deploy/nbspeak-deploy.sh` 只负责加载镜像和重启，不会更新服务器上的 quadlet，部署前需一次性在阿里云主机安装更新后的 `/etc/containers/systemd/nbspeak-server.container` 并执行 `systemctl daemon-reload`；`DATA_DIR` 同步写入 `/etc/nbspeak/server.env`。
- SQLite 数据文件（含 WAL/SHM）位于 `/var/lib/nbspeak/data`，需要纳入备份；部署服务端镜像前先备份数据库文件。
- 本次不升级客户端更新地址或 HTTPS；服务端仍监听现有 HTTP 地址/端口，客户端仍内置相同服务地址。

### 9. 限流与安全

- 服务端加入简单的进程内按 IP 限流（固定窗口或滑动窗口 Map，定期清理过期条目），配置默认值集中定义并允许测试覆盖；获取直连 peer IP 时使用 `axum::extract::ConnectInfo<SocketAddr>` 并在 `serve_on` 使用 `into_make_service_with_connect_info`。
- 默认建议：`POST /identity/register` 10 次/分钟/IP，`POST /domains/join` 20 次/分钟/IP，`POST /token` 120 次/分钟/IP；超限返回 429 `{"error": "请求过于频繁"}`，不产生副作用。
- 首版在 HTTP 上传输设备凭证与邀请码，仅在封闭测试使用；通过 256-bit 随机凭证、只存哈希、可重置/撤销、限流与不记录凭证控制风险，后续域名 + HTTPS 后无需改身份模型。

## Risks / Trade-offs

- **[旧客户端断代]** 服务端上线新 `/token` 后旧版 0.1.2 客户端立即无法加入 → 发布时同步部署服务端与客户端 `0.1.3`，先在封闭测试通知更新，不设计兼容分支。
- **[HTTP 明文凭证]** 未备案/无 HTTPS 前 Bearer 凭证和邀请码可能在链路被窃听 → 仅小范围测试使用、限流、凭证只存哈希、支持重置撤销；后续 HTTPS 变更不改客户端/服务端协议。
- **[LiveKit 在线查询失败或延迟]** LiveKit 不可用或响应慢会影响域详情延迟 → RoomService 调用 2 秒超时并降级为空参与者列表，域详情始终返回频道；客户端刷新失败仅显示错误不清空页面。
- **[同 identity 重复进房]** LiveKit identity = `user_id`，同一用户两个窗口同时进入同一频道会互相踢掉 → 符合当前单设备使用模型；未来多端同房间再改 per-session identity + metadata。
- **[频道删除后的旧 JWT]** 已签发的 12 小时 JWT 在频道删除后理论上仍可在 TTL 内重连被 LiveKit 回收前的房间 → 删除时 best-effort `delete_room` 断开在线成员、服务端不再签发新令牌；后续如需更严格可缩短 TTL 或接入 LiveKit 令牌撤销。
- **[SQLite 单点与备份]** 数据文件损坏会丢失用户/域/频道元数据 → 使用 WAL、事务、只增迁移；部署前备份 `/var/lib/nbspeak/data`，失败启动快速退出避免带病运行。
- **[客户端凭据半写入]** 凭据管理器与资料文件分开保存可能出现不一致 → 固定写入顺序，加载时任一缺失按无身份处理并清理残留，最坏情况用户重新设置昵称。
- **[进程内限流重启失效]** 重启后计数清零、单实例有效 → 当前单机部署足够；未来多实例/HTTPS 反代时引入共享限流或反向代理限流。

## Migration Plan

1. 在阿里云主机创建 `/var/lib/nbspeak/data`，更新 `/etc/containers/systemd/nbspeak-server.container` 增加可写卷并 `systemctl daemon-reload`，在 `/etc/nbspeak/server.env` 增加 `DATA_DIR=/var/lib/nbspeak/data`。
2. 构建并发布新的服务端镜像；启动时自动创建/迁移 SQLite。用 curl 验证注册、查询身份、建域、建频道、Bearer 请求 `/token` 及旧版匿名请求返回 401。
3. 构建并发布新版客户端（移除旧加入页，新增身份设置/域频道主页），验证首次注册、重启复用身份、创建域/邀请码加入、频道增删改、在线成员刷新、进入/离开语音与 401 重置路径。
4. 回滚策略：本 change 之前服务端不使用数据库，回滚到旧服务端镜像不会破坏数据目录；但旧客户端与旧服务端需同时回滚。后续迁移升级前先备份 `/var/lib/nbspeak/data`，新增迁移只允许前向兼容。
