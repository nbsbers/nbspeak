# Design

## Context

当前状态与约束（动机见 `proposal.md`）：

- 服务端只有无状态的 `/token` 与更新分发路由，没有数据库和用户资料；客户端每次加入填写昵称，服务端每次生成随机 LiveKit identity。
- 客户端与服务端都是 Rust；服务端使用 axum + 当前线程 Tokio runtime；客户端使用 Rune 窗口 + 独立会话线程 + HTTP 客户端，窗口尺寸 420×640。
- 现有需求：不兼容旧版客户端；权限体系要可扩展；LiveKit 已提供的在线状态、重连、静音、说话高亮、连接质量、房间生命周期等能力直接复用；只为邮箱验证码/账密体系保留扩展性，不提前建表或接口。
- 交互要求：主页面是双栏常驻页面，加入语音后不跳转新页面；设置页负责昵称、麦克风门限与更新；成员单独音量是“我对这个人的设置”，保存在客户端并在换频道/重启后保留。
- 客户端更新为手动一键更新，客户端与服务端版本独立；本次是不兼容 API 变更，服务端与新版客户端必须配套发布。

## Goals / Non-Goals

**Goals:**

- 用设备身份建立稳定 `user_id` 与昵称，所有后续登录方式共用同一用户标识和不透明凭证协议。
- 提供域、邀请码成员关系、语音频道管理、集中式权限校验和 LiveKit 在线成员展示。
- 客户端提供身份设置页、双栏主页面与设置页；双栏主页面持续展示域、频道、成员与底部控制栏，语音会话不切换页面。
- 域头像与频道提供三点图标菜单，按角色提供域/频道管理、复制、加入/离开与退出域等操作，复用 Rune 菜单与对话框组件。
- 提供设置页：修改昵称、调节麦克风噪声门限与查看电平、手动检查更新、重置本机身份。
- 支持按 `user_id` 的本地成员音量（0%–200%，跨频道/重启保留）与整体输出音量（0%–100%）。
- SQLite 持久化采用 SQLx + 纯 SQL 迁移，启动自动迁移、失败快速退出。
- 把权限规则、鉴权凭证解析、客户端凭证/偏好存储做成可扩展边界，后续加自定义角色、频道权限、账号密码或邮箱验证码时不需要重写房间与频道主流程。

**Non-Goals:**

- 不实现邮箱验证码、邮件发送、邮箱输入 UI、账号密码注册登录；不创建未来验证码表或占位接口。
- 不实现自定义角色、频道级权限覆盖、踢人/禁言/成员列表、转让域主、文字频道、好友、频道拖拽排序。
- 不自建在线状态表、WebSocket 控制面、房间生命周期管理或连接质量测量；分别复用 LiveKit RoomService / `ConnectionQuality` / 房间生命周期。
- 不把成员音量设置同步到服务端；不跨设备同步本机偏好。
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
- `PATCH /identity/me {nickname}`：校验 1–24 Unicode 标量，更新 `users.nickname` 与 `updated_at`，返回 `{user_id, nickname}`；`user_id` 不变；后续 `/identity/me` 与 `/token` 使用新昵称。昵称同时用于 LiveKit token `name` 与客户端显示。
- 接口清单：

```text
POST   /identity/register   {nickname} -> {user_id,nickname,token}
GET    /identity/me                    -> {user_id,nickname}
PATCH  /identity/me         {nickname} -> {user_id,nickname}
DELETE /identity/me                    -> {ok:true}
GET    /domains                        -> {domains:[{domain_id,name,role,is_owner}]}
POST   /domains             {name}     -> {domain_id,name,role,is_owner,invite_code}
POST   /domains/join        {invite_code} -> {domain_id,name,role,is_owner}
GET    /domains/{id}                   -> 域详情（owner 含 invite_code；channels 含 participants）
PATCH  /domains/{id}        {name}     -> {domain_id,name,role,is_owner,invite_code?}
POST   /domains/{id}/invite/rotate     -> {invite_code}
DELETE /domains/{id}                   -> {ok:true}
POST   /domains/{id}/leave             -> {ok:true}
POST   /domains/{id}/channels {name}   -> 频道信息
PATCH  /channels/{id}       {name}     -> 频道信息
DELETE /channels/{id}                  -> {ok:true}
POST   /token               {channel_id} -> {url,token}
```

- 域改名/删除/轮换邀请码仅 `owner`（`ManageDomain`/`ManageInvite`）；`POST /domains/{id}/leave` 仅普通成员可用，域主调用返回 400/409。删除域时先查询该域所有 `channel_id`，事务内删除 `domains` 行（外键级联清理成员与频道），提交后 best-effort 删除对应 LiveKit 房间；成员退出只删除自己的 `domain_members` 行，不影响频道与其他人。

### 4. 集中式权限模型

`permissions.rs` 定义：

```text
enum Permission {
    ViewDomain,
    JoinVoice,
    ManageChannels,
    ManageDomain,
    ManageInvite,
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
| `ManageInvite` | 否 | 是 |

退出域是成员自助操作，不授予管理权限，但普通成员必须能对自己的成员关系执行退出；域主退出由业务规则拒绝（域主不能退出自己的域）。

约束：

- HTTP handler、`/token`、域详情、频道管理、三点菜单对应服务端操作都只能通过权限函数授权，禁止在 handler 中直接比较 owner/role；客户端菜单只按角色裁剪显示项，不作为安全边界。
- `/token` 是进入语音的唯一授权入口：先按 `channel_id` 找到频道及其 `domain_id`（不存在返回 404），再检查 `JoinVoice`（非成员 403），通过后只按 `channel_id` 签发 LiveKit 房间令牌。
- 后续扩展自定义角色时新增 `domain_roles` / 成员多角色表，扩展 `permissions_for` 与查询实现；频道级权限覆盖新增 `channel_permission_overrides` 表，在 `require_domain_permission` 增加 channel 维度；`/token` 代码路径无需改结构。
- 踢人/静音等成员管理未来直接调用 LiveKit RoomService 原生接口，不在服务端维护第二份在线状态。

### 5. 域、邀请码与频道规则

- 域：`POST /domains` 在一个事务内插入 `domains` 与 owner 成员关系；名称 trim 后按 Unicode 标量计数 1–32；生成 128-bit 随机邀请码（Base64URL 或 Base32，唯一索引保证不重复，碰撞时重试）。
- 邀请码：固定每域一个，域主在域详情中可见；普通成员详情不返回该字段；加入接口对已是成员的用户幂等返回成功，不新增行。首版不做重置邀请码。
- 加入：`POST /domains/join { invite_code }` 查找域，使用 `INSERT OR IGNORE` 写入 member 关系后返回域摘要；无效邀请码返回 400/404 通用文案，防止枚举。
- 频道：创建/改名/删除均先通过 `require_domain_permission(..., ManageChannels)`；创建时在同一事务里计算 `MAX(position)+1` 并插入；唯一约束冲突映射为 409；改名只更新 `name`、保持 `channel_id`；删除先删数据库行，再 best-effort 调用 LiveKit `RoomClient::delete_room(channel_id)` 断开在线成员，LiveKit 失败不影响删除结果。
- 域资料/邀请码/删除：`PATCH /domains/{id} {name}` 校验 1–32 字符、`ManageDomain`，更新 `name`/`updated_at`；`POST /domains/{id}/invite/rotate` 需要 `ManageInvite`，生成新唯一邀请码并覆盖旧值；`DELETE /domains/{id}` 需要 `ManageDomain`，事务内删除域（级联删除成员和频道），提交后 best-effort 删除该域所有活跃 LiveKit 房间。`POST /domains/{id}/leave` 要求当前用户是成员且角色不是 owner，删除自己的成员行；域主调用返回 400/409。
- 不存在/不可见资源统一返回 404，无权限返回 403。

### 6. LiveKit 复用、在线成员与连接质量

- 直接复用 `livekit-api` 默认 feature 中的 `RoomClient::with_api_key(host, api_key, api_secret)`；将 `LIVEKIT_URL` 的 `ws://` 前缀转为 `http://`、`wss://` 转为 `https://` 后作为 RoomService 地址。`LIVEKIT_API_KEY` / `LIVEKIT_API_SECRET` 只在服务端使用，仍不输出日志。
- 频道 `channel_id` 即 LiveKit room 名：进入频道时 LiveKit 在首个参与者加入时自动创建房间，最后一人离开后按 LiveKit 默认超时回收；服务端不调用 `create_room`，不保存房间状态。
- `GET /domains/{domain_id}`：先查频道列表，随后用 `RoomClient::list_rooms(channel_ids)` 找出活跃房间，再对活跃房间调用 `list_participants` 获取 `identity`（即 `user_id`）与 `name`（即昵称）。LiveKit 调用设置短超时（约 2 秒），任何失败都降级为对应频道空参与者列表，不让域详情失败。
- 频道被删除时 `delete_room(channel_id)` 为 best-effort；当前在线成员会被断开，客户端清除当前频道语音状态并在主页面显示原因。
- 连接质量直接复用 LiveKit：客户端从 `Room::local_participant().connection_quality()` 读取初始值，并监听 `RoomEvent::ConnectionQualityChanged { participant, quality }` 中本机身份对应事件。界面用自绘蜂窝信号条图标（4 根由低到高的柱条，本地 Rune 元素/SVG，不依赖 kit 内置 glyph）与颜色表达： `Excellent` = 4 格绿色、`Good` = 3 格青绿色、`Poor` = 2 格橙色、`Lost` = 1 格红色、`Unknown`/未加入 = 0 格或不亮灰色、重连中 = 2 格橙色并可按需脉动；图标提供简短无障碍标签/悬浮提示（优秀/良好/较差/中断/未连接/重连中），不常驻文字说明。不自行计算 RTT/丢包。
- 客户端本地静音、说话高亮、重连、播放/采集与房间清理逻辑保持不变，只改加入凭据、目标房间来源与界面落点。

### 7. 客户端页面结构：身份设置页、双栏主页、设置页

页面状态从 `Page::{Join, Room}` 改为：

```text
Page::IdentitySetup   首次启动/身份失效/重置后设置昵称
Page::Main            双栏主页面（域/频道 + 语音会话共用一个页面）
Page::Settings        设置页（昵称、麦克风门限、检查更新、重置身份）
```

不再存在独立房间页；`in_voice` 由 `UiState` 中活动会话与快照派生。`UiState::default()` 构造“无身份、空主页、未加入语音”状态，保证 `--snap`/单测不读取真实系统凭据与本地偏好；真实应用在 `main.rs` 的 `init` 中注入存储并加载身份与音量偏好。

#### 7.0 文案与 UI/UX 原则

- 所有页面保持简洁：禁止说明性段落、副标题教程、操作步骤、功能解释、操作提示语（如“双击频道加入”“请先离开语音频道再更新”）或手册式文案；只显示必要标签、当前值、简短状态词、简短错误与按钮/菜单动作文字。
- 交互通过 UI/UX 状态表达：选中/活动高亮、悬浮/按下态、禁用态、加载态、颜色与图标变化、图标按钮、三点菜单、确认弹层；图标按钮提供无障碍标签或悬浮提示（tooltip），但不常驻页面显示解释句。
- 连接质量只用蜂窝信号条图标+颜色表达，麦克风电平只用麦克风图标内部填充占比表达，不显示“连接质量：优秀”类常驻文字或独立电平进度条/百分比；辅助信息通过无障碍标签/tooltip 提供。
- 身份设置页只保留产品名、昵称 `TextInput` 与创建按钮；校验错误只在字段下显示简短文本（如“昵称不能为空”），无副标题或介绍段落。
- 主页面空域/空频道只用操作按钮或空白/占位表达，不写引导段落；空频道不显示说明句；状态只使用短词（`加入中…`、`已复制`、`语音中`）；警告只显示短标签（`降噪不可用`、`麦克风不可用`、`输出设备不可用`、`重连中`）。
- 设置页区域只使用短标签（`身份`、`昵称`、`麦克风`、`噪声门限`、`更新`、`当前版本`）；不显示解释段落。语音中检查更新按钮禁用并显示简短状态 `语音中`（可带 tooltip），不显示长句提示。
- 破坏性确认弹层只包含简短标题与操作按钮（如“删除频道？”+ `取消`/`删除`；“重置本机身份？”+ `取消`/`重置`），不写说明段落；复制/保存反馈使用短暂 toast/状态词（`已复制`/`已保存`）。
- UI 自动化测试断言关键标签、图标按钮的 accessibility label、菜单项、禁用/高亮/加载状态与简短错误，不依赖说明性文案；场景快照保持简洁。

#### 7.1 双栏主页面（420×640）

```text
+--------+----------------------------------------+
| 域栏   | 当前域：开黑基地        邀请码：XXXX    |
| (64px) | [新建频道/频道管理（仅域主）]            |
| [N][...] |                                      |
| [开][...]| 语音频道（滚动）                        |
| [游][...]| +------------------------------------+ |
|        | | 大厅 [...] 小明(我) 阿强 [喇叭] 80%| |
|        | |          小美 静音 [喇叭] 100%     | |
|        | | 二队 [...] 空                      | |
|        | +------------------------------------+ |
|        | [警告/错误/离线原因提示区]              |
|        | +------------------------------------+ |
| [+][设置]| 小明   [信号条图标]                    | |
|        | [喇叭====o====] 100%                   | |
|        | [麦克风填充图标]        [退出图标]      | |
|        | +------------------------------------+ |
+--------+----------------------------------------+
```

- **左侧窄栏**：宽度约 64px；域头像为方形或圆形按钮，文字为域名裁剪后首个 Unicode 字符的大写形式（如 `nbspeak`→`N`、`开黑基地`→`开`），选中域高亮；点击切换当前域。每个域头像带三点图标按钮（`IconButton` + 本地三点 SVG，短标签/无障碍名“域菜单”），点击只打开菜单不切换域。底部提供 `+` 创建/加入域入口（展开内联创建域与邀请码加入表单，无域时右栏也可显示空状态入口）与设置齿轮入口。入口图标使用 `IconButton`/`icon`，不足的内置图标以本地 SVG `Icon` 常量补充，并提供无障碍标签。
- **右侧频道区**：顶部显示当前域名；域主额外显示邀请码与频道管理操作（新建、改名、删除）。下方列出全部语音频道及每个频道当前全部成员昵称（空频道显示空状态）；每个频道行尾部有三点图标按钮（短标签“频道菜单”），点击只打开菜单不触发双击加入。已加入频道高亮，其成员列表以 LiveKit 实时快照为准显示本机“我”、静音标记、说话高亮，并为当前频道的每个远端成员提供可展开的喇叭图标音量控件；未加入频道的成员只展示最近一次轮询得到的昵称，MUST NOT 显示正在说话提示、说话高亮或静音状态。
- **进入/切换语音**：双击频道或选择频道三点菜单的“加入频道”触发加入，双击使用 Rune `El::on_double_press`；单击频道行本身仅选中/不加入。加入成功后停留在本页面；加入中禁用重复进入并显示“加入中…”状态。已在一个频道时加入另一个频道，先离开当前频道释放音频资源，再进入目标频道；双击当前频道为 no-op。失败留在主页面显示简短原因；401 清除本机身份进入身份设置页。
- **轮询**：停留在主页面期间每 3 秒调用一次域详情刷新所有频道成员（包括已加入语音时刷新其他频道）；已加入频道的成员/静音/说话状态叠加实时 LiveKit 快照。离开主页面（进入设置页/身份设置页）或关闭应用时停止轮询；返回主页面立即刷新一次。
- **警告与错误**：降噪不可用、麦克风不可用、输出设备不可用、重连中等警告在右侧提示区显示，可多条共存且去重；离开/最终断开原因也在该区域显示。
- **三点菜单**：左栏域头像与右侧频道行通过三点图标按钮打开操作菜单，详见 7.3；不使用右键触发。
- **底部高控制栏**：固定在右侧底部，始终显示：
  - 当前用户昵称；
  - 连接质量：采用蜂窝信号条图标（4 根柱条）+ 颜色表示，不常驻文字；`Excellent` 4 格绿色、`Good` 3 格青绿色、`Poor` 2 格橙色、`Lost` 1 格红色、未加入灰色空闲、重连中 2 格橙色；提供无障碍标签/悬浮提示（优秀/良好/较差/中断/未连接/重连中）；
  - 带喇叭图标的整体音量滑块（0%–100%，默认 100%，步长 5%，未加入时也可预设，进入会话时生效）；
  - 麦克风图标静音键：图标内部从底部向上的填充高度占比实时表示本机麦克风电平（复用 `MicLevelIcon` 组件；未加入或静音时填充为 0，静音态显示斜线/警告色与无障碍标签；点击切换静音；未加入时禁用）；
  - 带退出图标的离开按钮（未加入时禁用；点击离开频道并保持主页面，清空当前频道高亮，恢复空闲状态）。
  噪声门限与设置页麦克风电平图标放在设置页；底部只保留麦克风静音键自身作为电平图标。

#### 7.2 设置页

主页面左栏设置入口进入 `Page::Settings`，顶部有“设置”标题与“返回”按钮。打开设置页期间：

- 当前选中的域、主页面状态、语音会话（若在语音中）保持不断开，音频继续播放/采集；主页面轮询暂停，返回主页面时立即刷新。
- 设置页包含三个区域：

```text
+--------------------------------------+
| 设置                         [ 返回 ] |
|                                      |
| 身份                                  |
| 昵称 [ 小明                      ]   |
| [ 保存修改 ]        [ 重置本机身份 ]   |
|                                      |
| 麦克风                                |
| [麦克风图标内部填充表示本机电平]         |
| 噪声门限                       -40 dBFS|
| [===========o================]        |
|                                      |
| 关于与更新                            |
| 当前版本 v0.1.3                      |
| [ 检查更新 ]                          |
| 检查中…/已是最新/更新失败原因          |
+--------------------------------------+
```

1. **身份（昵称修改与重置）**
   - 昵称输入框预填当前昵称；保存前校验 trim 后 1–24 Unicode 标量，非法只在字段下显示错误且不发请求。
   - 合法时调用 `PATCH /identity/me`（Bearer），保存期间按钮禁用显示“保存中…”；成功更新本地 `profile.json`、`UiState`/底部控制栏/本机成员显示名。若正在语音中，同时发送 `SessionCommand::SetLocalName(String)`，会话线程调用 LiveKit `LocalParticipant::set_name` 更新当前房间显示名并刷新本机快照；远端通过 `ParticipantNameChanged` 同步。失败留页显示可读错误；401 清除身份回到 `IdentitySetup`。
   - “重置本机身份”必须二次确认：确认后先离开当前语音会话（若有）释放音频设备，再 best-effort 调用 `DELETE /identity/me` 撤销凭证，清空本地凭证/资料/主页/音量会话状态并进入 `IdentitySetup`；取消不做任何变化。
2. **麦克风**
   - 显示复用 `MicLevelIcon` 的麦克风图标（内部从底部向上的填充高度占比实时表示本机电平，不显示独立进度条或百分比文字；未加入/静音时为 0）与噪声门限滑块（-60..-20 dBFS、步长 1、默认 -40、当前 dBFS 值显示）；复用现有 `UiState.threshold` 与 `apply_threshold`（会话中直接写原子量，下一帧生效）；不跨应用重启保留。
3. **检查更新**
   - 显示当前 `CLIENT_VERSION` 与手动检查/一键更新按钮和状态；复用现有 `UpdateStatus`/`start_update`/更新流程，复用 `rune-update`；不自动检查。
   - 允许触发条件：位于设置页且无活动语音会话、未加入中、未关闭中、未在更新；在语音中按钮禁用并仅显示简短状态“语音中”（可带 tooltip）；失败显示简短原因可重试；更新完成后按既有逻辑重启应用。
   - 旧加入页底部的版本/更新区块移除，统一放到设置页。

#### 7.3 域与频道三点菜单

- 在每个域头像上叠加/附带三点图标按钮（本地 SVG 三点图标 + `IconButton`，无障碍名“域菜单”），在每个频道行尾放置三点图标按钮（无障碍名“频道菜单”）；点击按钮使用 `on_press` + `rune_kit::context_menu(key, trigger, point)` / `Menu` overlay 锚定到按钮/指针位置打开菜单，不使用右键触发。点击三点按钮不得切换域或触发频道加入/双击。同一时间只保留一个菜单，选择菜单项、点击菜单外区域、按 Escape 或窗口失焦时关闭。菜单项使用 `Menu`/`PopupMenu` 现有组件，图标与文案均可无障碍访问。
- 菜单项按角色与当前状态生成（客户端只按服务端返回的 `role`/`is_owner` 裁剪显示，服务端仍强制权限校验）：

| 对象 | 普通成员 | 域主 |
|---|---|---|
| 域头像 | 复制域名、退出域 | 新建频道、重命名域、复制邀请码、重置邀请码、删除域 |
| 频道行 | 加入频道（非当前）或离开频道（当前）、复制频道名称 | 同左，另加 重命名频道、删除频道 |

- 复制操作走客户端 `Clipboard` trait：Windows 实现调用系统剪贴板 API（`OpenClipboard`/`EmptyClipboard`/`SetClipboardData`/`CloseClipboard`，复用 `windows-sys` 依赖），测试用内存假实现；复制成功后 `UiState` 显示短暂“已复制”反馈（约 2 秒），不发起服务端请求。邀请码只有域主菜单含复制项；普通成员没有邀请码数据。
- 改名与新建频道通过弹层/内联输入收集名称并复用同一 1–32 字符校验；删除域、删除频道、退出域、重置邀请码必须经过二次确认弹层（复用 rune-kit dialog/确认态），弹层只有简短标题与取消/确认按钮，不写说明段落；取消无副作用、确认期间禁用重复提交；请求失败显示简短错误并保留原状态。
- 成功后更新本地状态并刷新：
  - 重命名域：更新当前域名称、左栏头像文字为 `new_name` 首字符大写、域列表缓存；
  - 重命名频道：更新频道行与活动频道标题，`channel_id` 不变；
  - 创建/删除频道：刷新频道列表；删除当前所在频道时先/同时离开语音会话、释放音频并将底部控制栏恢复未连接；
  - 重置邀请码：用服务端返回的新邀请码替换本地域详情中的邀请码，旧码立即失效；
  - 退出域 / 删除当前域：若语音会话属于该域，先离开语音，再移除该域并自动选中剩余域或空状态；成员退出域与域主删除域分别调用 `POST /domains/{id}/leave` 与 `DELETE /domains/{id}`；
  - 任何操作收到 401：清除本机凭证、关闭菜单并进入身份设置页；403/400/500 在右侧提示区显示可读错误。
- 新增服务端接口按第 3/4/5 节实现，客户端菜单不引入额外服务端通知或轮询机制，操作后立即刷新域详情。

#### 7.4 客户端场景与测试

- 移除 `join-*` 与 `room-*` 场景，新增：
  - `identity-setup`
  - `home-empty`
  - `home-channels`
  - `home-owner`
  - `home-in-voice`
  - `home-speaking`
  - `home-muted`
  - `home-denoise-warn`
  - `home-reconnecting`
  - `settings-default`
- UI 测试覆盖双栏布局、域首字母头像、三点菜单按角色显示/点击不触发切换或进入/关闭/确认/复制/操作更新、双击加入、底部控制栏各状态与禁用态、蜂窝信号条数量与颜色、麦克风图标内部填充比例、频道高亮、成员列表/音量控件、本机说话即时高亮、未加入频道不显示说话/静音实时状态、设置页昵称/门限/更新/重置、401 路径；`SCENES` 与 `ui/mod.rs` 测试同步更新。

### 8. 客户端凭证、本地偏好与音频控制

#### 8.1 本机凭证与本地偏好存储

- 凭证通过 trait 抽象（`IdentityStore::load/save/clear`），Windows 实现使用凭据管理器 `CredWriteW`/`CredReadW`/`CredDeleteW`（target 固定 `nbspeak/device-token`），或等价 DPAPI 加密文件；测试用内存假实现，不触碰真实系统凭据。
- 非敏感资料保存在 `%LOCALAPPDATA%\nbspeak\profile.json`（`user_id`、`nickname`）；写入顺序先资料后凭证，加载时两者缺一或损坏按无身份清理残留。
- 成员音量偏好保存在 `%LOCALAPPDATA%\nbspeak\audio_prefs.json`（`{ "member_volumes": { "<user_id>": 80, ... } }`），只保存在客户端，不上传服务端；变更即写（临时文件+替换或安全覆盖），损坏/缺失时忽略并默认 100；切换频道、重启应用后保留。成员音量控件显示在已加入频道的远端成员行，点击喇叭图标展开滑块（0%–200%、步长 10%）。
- 日志、错误与更新产物中不得出现原始凭证；音量偏好不含敏感信息。

#### 8.2 音频增益与混音

- `Mixer<K>` 的每路源从 `VecDeque<f32>` 扩展为 `{ samples: VecDeque<f32>, gain: f32 }`，并增加 `master_gain: f32`（默认 1.0）；提供 `set_source_gain`（clamp 0.0..=2.0）、`set_master_gain`（clamp 0.0..=1.0）。
- `mix_into`：每路弹出采样乘以该路 `gain` 后求和，再乘以 `master_gain`，最后 `clamp(-1.0, 1.0)`；保持现有有界缓冲/静音填充行为与削波不变量。
- `PlaybackLink` 维护按 `user_id` 的成员增益表：`subscribe_reader` 新建源时立即应用该 identity 当前增益；`set_member_volume(identity, volume)` 更新该 identity 的所有轨道源；重连/新音轨自动继承；退出/清空时清理会话内状态。UI 在启动会话时把本地 `audio_prefs` 中的成员音量传给会话/播放链路，后续改动通过 `SessionCommand::SetMemberVolume` 下发。
- 整体音量：`UiState.master_volume` 默认 100（会话内有效，新语音会话恢复 100%），通过 `SessionCommand::SetMasterVolume` 下发到 `Mixer.master_gain`；未加入语音时可在底部预设，进入会话时应用；不影响本机麦克风链路。
- `SessionCommand` 增加 `SetMasterVolume`、`SetMemberVolume { user_id, volume }`、`SetLocalName(String)`；`SessionHandle` 暴露对应方法并在会话循环中处理（房间连接前后均需处理音量/静音命令）。
- 测试：`Mixer` 单源增益、多源独立增益、master 增益、200% 削波不爆音；`PlaybackLink` 按 identity 多轨、重连继承、离开清理；本地偏好存储读写/损坏回退；麦克风发送不受播放音量影响。

#### 8.3 连接质量数据流

- 客户端快照增加 `ConnectionQuality { Unknown, Excellent, Good, Poor, Lost }`（映射 LiveKit 同名枚举）。
- 会话线程连接后从 `room.local_participant().connection_quality()` 初始化；`handle_live_event` 处理 `RoomEvent::ConnectionQualityChanged { participant, quality }`，当 identity 等于本机 identity 时更新 `SessionState` 并推送快照事件；重连状态由现有 `ConnectionState::Reconnecting` 派生。
- UI 底部控制栏使用自绘蜂窝信号条图标（4 根柱条）与颜色：
  - 无活动会话 → 灰色 0 格/空闲，无障碍标签“未连接”；
  - 重连中 → 橙色 2 格（可选脉动），无障碍标签“重连中”；
  - 否则按 LiveKit 等级映射：优秀 4 格绿色、良好 3 格青绿色、较差 2 格橙色、中断 1 格红色，并带对应无障碍标签/悬浮提示。
- 不新增网络探测线程或服务端接口。

#### 8.4 本机说话状态与低延迟高亮

- 远端成员说话继续使用 LiveKit `RoomEvent::ActiveSpeakersChanged` 更新 `RoomState.speakers`（服务端检测，客户端不重造 VAD）。
- 本机成员不等待服务端回声：复用麦克风处理管线的门限结果作为本机说话状态。`MicProcessor::process_beat` 在每拍（20ms）返回/写入 `local_speaking`：未静音且 `GateDecision::Pass`（包含 300ms 保持期）为 true；`muted`、门限静音 `GateDecision::Silence`、降级重置或停止时为 false。`MicWorkerConfig` 新增共享 `Arc<AtomicBool>`（`speaking`），由工作线程每拍写入。
- `SessionHandle` 持有同一 `local_speaking` 原子量并在 20Hz `meter_tick` 读取；`RoomState`/快照增加本机说话来源，快照构造时：
  - 本机 `Member.speaking` 取本地 `local_speaking`（不因服务端 `ActiveSpeakersChanged` 中本机身份而抖动/延迟）；
  - 远端 `Member.speaking` 取 `speakers` 集合。
- `SetMuted` 命令到达时立即写 `local_speaking = false` 并推送快照；麦克风停止/释放时清零。界面下一次刷新（20Hz 快照，≤100ms 内）即可显示/取消本机高亮，不依赖 `ActiveSpeakersChanged` 往返。
- 未加入频道只保存轮询成员昵称，不产生说话/静音状态字段，不显示说话高亮或静音标记；只有当前已加入频道的成员列表消费实时快照状态。
- 测试：`MicProcessor` 达标立即 true、保持期 true、静音/静音帧/停止 false；`SessionState` 本机用本地状态、远端用服务端集合；界面未加入频道成员不出现 speaking 标记；静音点击立即清除本机高亮。

### 9. 部署与配置

- 服务端新增 `DATA_DIR` 配置，开发默认值为当前工作目录下的 `data`；生产在 `/etc/nbspeak/server.env` 设置 `DATA_DIR=/var/lib/nbspeak/data`。
- `deploy/nbspeak-server.container` 增加 `Volume=/var/lib/nbspeak/data:/var/lib/nbspeak/data`（可读写）；host 上创建 `/var/lib/nbspeak/data`。
- 由于 `deploy/nbspeak-deploy.sh` 只负责加载镜像和重启，不会更新服务器上的 quadlet，部署前需一次性在阿里云主机安装更新后的 `/etc/containers/systemd/nbspeak-server.container` 并执行 `systemctl daemon-reload`；`DATA_DIR` 同步写入 `/etc/nbspeak/server.env`。
- SQLite 数据文件（含 WAL/SHM）位于 `/var/lib/nbspeak/data`，需要纳入备份；部署服务端镜像前先备份数据库文件。
- 本次不升级客户端更新地址或 HTTPS；服务端仍监听现有 HTTP 地址/端口，客户端仍内置相同服务地址。

### 10. 限流与安全

- 服务端加入简单的进程内按 IP 限流（固定窗口或滑动窗口 Map，定期清理过期条目），配置默认值集中定义并允许测试覆盖；获取直连 peer IP 时使用 `axum::extract::ConnectInfo<SocketAddr>` 并在 `serve_on` 使用 `into_make_service_with_connect_info`。
- 默认建议：`POST /identity/register` 10 次/分钟/IP，`POST /domains/join` 20 次/分钟/IP，`POST /token` 120 次/分钟/IP；超限返回 429 `{"error": "请求过于频繁"}`，不产生副作用。
- 首版在 HTTP 上传输设备凭证与邀请码，仅在封闭测试使用；通过 256-bit 随机凭证、只存哈希、可重置/撤销、限流与不记录凭证控制风险，后续域名 + HTTPS 后无需改身份模型。

## Risks / Trade-offs

- **[旧客户端断代]** 服务端上线新 `/token` 后旧版 0.1.2 客户端立即无法加入 → 发布时同步部署服务端与客户端 `0.1.3`，先在封闭测试通知更新，不设计兼容分支。
- **[HTTP 明文凭证]** 未备案/无 HTTPS 前 Bearer 凭证和邀请码可能在链路被窃听 → 仅小范围测试使用、限流、凭证只存哈希、支持重置撤销；后续 HTTPS 变更不改客户端/服务端协议。
- **[LiveKit 在线查询失败或延迟]** LiveKit 不可用或响应慢会影响域详情延迟 → RoomService 调用 2 秒超时并降级为空参与者列表，域详情始终返回频道；主页面每 3 秒轮询的请求量对当前小圈子足够，失败显示错误不清空页面。
- **[同 identity 重复进房]** LiveKit identity = `user_id`，同一用户两个窗口同时进入同一频道会互相踢掉 → 符合当前单设备使用模型；未来多端同房间再改 per-session identity + metadata。
- **[频道删除后的旧 JWT]** 已签发的 12 小时 JWT 在频道删除后理论上仍可在 TTL 内重连被 LiveKit 回收前的房间 → 删除时 best-effort `delete_room` 断开在线成员、服务端不再签发新令牌；后续如需更严格可缩短 TTL 或接入 LiveKit 令牌撤销。
- **[SQLite 单点与备份]** 数据文件损坏会丢失用户/域/频道元数据 → 使用 WAL、事务、只增迁移；部署前备份 `/var/lib/nbspeak/data`，失败启动快速退出避免带病运行。
- **[客户端凭据/偏好文件不一致]** 凭据管理器、资料文件与音量偏好文件分别保存可能出现部分缺失或损坏 → 固定写入顺序，加载时任一必需项缺失按无身份清理；音量偏好损坏按默认 100% 处理；最坏情况用户重新设置昵称/成员音量。
- **[设置页改名时语音中同步失败]** `PATCH /identity/me` 成功但 LiveKit `set_name` 失败 → 保留服务端与本地新昵称，当前房间显示名略滞后至下次进入；记录警告提示用户，不阻断保存。
- **[进程内限流重启失效]** 重启后计数清零、单实例有效 → 当前单机部署足够；未来多实例/HTTPS 反代时引入共享限流或反向代理限流。

## Migration Plan

1. 在阿里云主机创建 `/var/lib/nbspeak/data`，更新 `/etc/containers/systemd/nbspeak-server.container` 增加可写卷并 `systemctl daemon-reload`，在 `/etc/nbspeak/server.env` 增加 `DATA_DIR=/var/lib/nbspeak/data`。
2. 构建并发布新的服务端镜像；启动时自动创建/迁移 SQLite。用 curl 验证注册、查询/修改身份、建域、建频道、Bearer 请求 `/token` 及旧版匿名请求返回 401。
3. 构建并发布新版客户端（身份设置页 + 双栏主页面 + 设置页），验证首次注册、重启复用身份、创建域/邀请码加入、频道增删改、双栏与首字母头像、双击进入/切换频道且停留主页面、底部控制栏、成员/整体音量与本地持久化、设置页改名/门限/更新/重置、在线成员刷新与 401 重置路径。
4. 回滚策略：本 change 之前服务端不使用数据库，回滚到旧服务端镜像不会破坏数据目录；但旧客户端与旧服务端需同时回滚。后续迁移升级前先备份 `/var/lib/nbspeak/data`，新增迁移只允许前向兼容。
