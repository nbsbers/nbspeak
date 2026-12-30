# Tasks

## 1. 服务端数据库基础

- [ ] 1.1 在 `crates/nbspeak-server/Cargo.toml` 引入 SQLx（`runtime-tokio`、`sqlite`、`migrate`）及凭证生成/哈希所需依赖，运行 `cargo check -p nbspeak-server` 确认依赖可用。
- [ ] 1.2 在 `crates/nbspeak-server/migrations/` 创建初始 SQL 迁移，包含 `users`、`auth_tokens`、`domains`、`domain_members`、`voice_channels` 及全部唯一/普通索引，运行 `cargo test -p nbspeak-server` 验证迁移可在临时数据库执行。
- [ ] 1.3 实现 `db.rs`：打开/创建 SQLite、WAL、busy_timeout、foreign_keys、迁移执行与 `Db` 共享状态；测试验证重启复用同一文件、外键约束启用、损坏/不可写目录启动返回明确错误。
- [ ] 1.4 在 `config.rs` 增加 `DATA_DIR`（开发默认 `data`）及测试，验证默认值、显式路径和 `Debug` 输出不泄露新配置中的敏感信息。
- [ ] 1.5 在启动流程绑定端口前初始化数据库并执行迁移，失败时输出错误并以非零状态退出；测试覆盖不可用 `DATA_DIR` 不监听端口。

## 2. 设备身份与鉴权

- [ ] 2.1 实现 `identity.rs` 的昵称校验（trim、1–24 Unicode 标量）、UUID `user_id`、256-bit 随机凭证生成与 SHA-256 哈希，单元测试覆盖边界长度、空白裁剪、凭证不可预测与哈希不可逆。
- [ ] 2.2 实现 `POST /identity/register`，合法返回 `{user_id,nickname,token}` 并仅存 token 哈希，非法 JSON/昵称返回 400 且不写库；HTTP 测试覆盖成功、非法输入、原始 token 不落库。
- [ ] 2.3 实现 Bearer 解析与 `GET /identity/me`，校验哈希、`revoked_at`、`expires_at`、`disabled_at`，缺失/无效/撤销凭证返回 401；测试覆盖成功查询、无效凭证、已撤销用户。
- [ ] 2.4 实现 `DELETE /identity/me` 撤销当前凭证，撤销后 `/identity/me` 与 `/token` 均返回 401；测试覆盖成功撤销与未认证 401。
- [ ] 2.5 添加响应/错误/日志不泄露原始凭证或哈希的测试，覆盖注册、无效凭证、数据库错误路径。

## 3. 集中权限与域/频道服务

- [ ] 3.1 实现 `permissions.rs` 的 `Permission`、角色权限映射与统一 `require_domain_permission` 查询，单元测试覆盖 member/owner/非成员对不同权限的允许与拒绝。
- [ ] 3.2 实现域邀请码生成与 `POST /domains`、`GET /domains`，事务写入域与 owner 成员关系，测试覆盖合法创建、名称边界、未认证 401 及列表只返回已加入域。
- [ ] 3.3 实现 `POST /domains/join`，测试覆盖有效邀请码加入、重复加入幂等、无效邀请码拒绝、普通成员域详情不返回 `invite_code`、非成员查看域返回 403/404。
- [ ] 3.4 实现 `GET /domains/{domain_id}` 基础详情与频道排序，测试覆盖成员可见、非成员拒绝、owner 可见邀请码、频道按 `position` 返回且不包含已删除频道。
- [ ] 3.5 实现域主频道创建/改名/删除接口与名称 1–32、域内唯一、位置追加、`channel_id` 不变、非域主 403、重复名 409；测试覆盖每个场景及数据库状态无副作用。
- [ ] 3.6 实现 LiveKit RoomService 在线成员查询（`ws/wss`→`http/https`、`list_rooms`/`list_participants`、短超时降级），测试覆盖有参与者返回身份昵称、空频道、LiveKit 不可用时仍返回完整频道列表。
- [ ] 3.7 实现频道删除时 best-effort 调用 LiveKit `delete_room`；在有本地 LiveKit 的集成测试中验证删除后频道不可用且在线成员被断开，LiveKit 不可用不影响数据库删除。
- [ ] 3.8 实现基于 `ConnectInfo` 的按 IP 限流中间件/辅助层，覆盖注册、加入域与 `/token`，使用测试可配置的低阈值验证超限返回 429 且不产生用户、成员关系或令牌。

## 4. `/token` 改造

- [ ] 4.1 将 `token.rs` 的输入校验改为 `channel_id`，移除请求体昵称与随机 identity，`issue_token` 使用 `AuthUser.user_id` 与 `nickname` 签发限定房间 JWT；单元测试覆盖稳定 identity、昵称来自资料、12 小时 TTL、授权声明与频道绑定。
- [ ] 4.2 在 `http.rs` 中为 `POST /token` 接入 Bearer 鉴权、频道存在性与 `JoinVoice` 权限检查，返回 400/401/403/404 对应错误且失败不签发令牌；HTTP 测试覆盖旧版 `{room,nickname}` 匿名请求返回 401。
- [ ] 4.3 更新服务端启动/路由测试，验证令牌签发、响应不泄露 `LIVEKIT_API_SECRET`、限流与数据库状态隔离。

## 5. 客户端凭证存储与 HTTP/会话层

- [ ] 5.1 新增本机身份存储 trait 与 Windows 凭据管理器实现（`CredWriteW`/`CredReadW`/`CredDeleteW`），资料文件保存 `%LOCALAPPDATA%\nbspeak\profile.json`，写入顺序与缺失清理逻辑明确；使用内存假实现做单元测试，不触碰真实系统凭据。
- [ ] 5.2 更新 `session/token_client.rs`：请求体改为 `{channel_id}` 并携带 `Authorization: Bearer`，新增 401/403/404 分类与可读错误；测试覆盖请求头与请求体、401、403/404、超时与不泄露凭证。
- [ ] 5.3 重构 `session/runner.rs` 的 `SessionHandle::spawn/try_spawn` 与 `run_session` 为接收凭证与 `channel_id`，移除昵称参数；更新相关单元测试与本地假服务测试，验证成功、失败、离开与令牌请求路径。
- [ ] 5.4 将 `SessionHandle`/桥接层错误路径接入 401 身份失效事件（或以可区分结束原因传递），验证客户端能识别身份失效并清理状态。

## 6. 客户端身份页、域频道主页与场景

- [ ] 6.1 扩展 `UiState` 与 `Page` 为 `IdentitySetup`/`Home`/`Room`，新增身份状态、域/频道数据结构、域主标记与错误状态；纯状态单元测试覆盖首次启动、身份加载、重置、401 清理、域/频道操作状态转换。
- [ ] 6.2 实现身份设置页视图：昵称输入、注册按钮、提交中状态、可读错误与校验；测试覆盖默认渲染、非法输入不请求、成功进入主页、界面在慢请求期间可响应。
- [ ] 6.3 实现域/频道主页视图：域列表、创建域、邀请码加入、切换域、频道列表、频道在线成员、owner 的邀请码与频道管理入口、普通成员隐藏管理入口；UI 测试覆盖各入口与错误显示。
- [ ] 6.4 实现主页后台数据加载与 3 秒轮询工作线程，通过 `AppHandle::update` 更新域详情，进入房间/关闭应用时停止刷新；测试验证轮询在进入房间后停止、请求失败保留页面可重试、状态不冻结。
- [ ] 6.5 更新房间页进入/离开流程：从当前频道携带凭证获取令牌，房间页显示域名与频道名，离开返回原域频道页并刷新，401 回身份设置页，403/404/连接失败显示原因；测试覆盖全部转换。
- [ ] 6.6 更新 `ui/mod.rs` 的 `SCENES`：移除 `join-*`，新增 `identity-setup`、`home-empty`、`home-channels`、`home-owner` 并适配现有 5 个房间场景；运行单元测试与全部场景 `--snap`/`--tree` 验证输出非空且关键元素存在。
- [ ] 6.7 在 `main.rs` 初始化流程加载真实本机身份存储，确保 `--snap`/测试默认不读取真实凭据；验证 `--selfcheck` 仍通过。

## 7. 部署与文档

- [ ] 7.1 更新 `deploy/nbspeak-server.container` 增加 `/var/lib/nbspeak/data` 可写卷，并记录服务器侧需同步 quadlet、创建数据目录与 `DATA_DIR` 的部署步骤（设计/部署脚本或相关运维文件）；验证 Podman 容器可写入该目录。
- [ ] 7.2 更新 `README.md` 中事实性的环境变量表（新增 `DATA_DIR`）、本地开发栈与 `/identity/*`、`/domains/*`、`/token` 的 curl 示例；保持 README 风格，只写事实说明，不加入手册、验收清单、已知限制或功能叙述；逐条验证文档命令可执行。
- [ ] 7.3 检查 `.gitignore` 忽略本地开发 `data/` 数据库目录及临时数据库文件，验证工作区不会出现未跟踪数据库文件。

## 8. 集成验证与回归

- [ ] 8.1 更新 `runner.rs` 中依赖昵称的集成测试为“注册设备身份 → 创建域/频道 → 进入频道”，并让双会话、改名、重连、麦克风、播放测试全部在新协议下通过；验证 `NBSPEAK_SKIP_HEAVY_TESTS` 下快速测试仍通过。
- [ ] 8.2 增加域/频道端到端集成验证：两个用户注册、一人建域/频道并邀请另一人加入、双方能进入同一频道、非成员进频道被拒、频道删除后在线成员返回频道页；验证本地服务端 + LiveKit 栈通过。
- [ ] 8.3 运行 `cargo test --workspace`、`cargo build --workspace --release` 并确认全部通过且无新增警告。
- [ ] 8.4 运行 Rune `check`（如项目已有命令）与全部 `--snap`、`--tree`、`--selfcheck` 检查，清理生成的临时截图与测试数据库文件。
- [ ] 8.5 运行 `openspec validate device-identity-voice-channels --strict`，确认 proposal、delta specs、design、tasks 全部通过校验。
