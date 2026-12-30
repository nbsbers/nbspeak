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
- [ ] 2.4 实现 `PATCH /identity/me` 修改昵称：校验 1–24 字符、保持 `user_id` 不变、更新 `nickname`/`updated_at`；测试覆盖成功修改后 `/identity/me` 与新 `/token` 显示名变化、非法输入 400、未认证 401 且原昵称不变。
- [ ] 2.5 实现 `DELETE /identity/me` 撤销当前凭证，撤销后 `/identity/me` 与 `/token` 均返回 401；测试覆盖成功撤销与未认证 401。
- [ ] 2.6 添加响应/错误/日志不泄露原始凭证或哈希的测试，覆盖注册、修改昵称、无效凭证、数据库错误路径。

## 3. 集中权限与域/频道服务

- [ ] 3.1 实现 `permissions.rs` 的 `Permission`（`ViewDomain`/`JoinVoice`/`ManageChannels`/`ManageDomain`/`ManageInvite`）、角色权限映射与统一权限查询，单元测试覆盖 member/owner/非成员对不同权限的允许与拒绝，以及退出域仅允许普通成员自助。
- [ ] 3.2 实现域邀请码生成与 `POST /domains`、`GET /domains`，事务写入域与 owner 成员关系，测试覆盖合法创建、名称边界、未认证 401 及列表只返回已加入域。
- [ ] 3.3 实现 `POST /domains/join`，测试覆盖有效邀请码加入、重复加入幂等、无效邀请码拒绝、普通成员域详情不返回 `invite_code`、非成员查看域返回 403/404。
- [ ] 3.4 实现 `GET /domains/{domain_id}` 基础详情与频道排序，测试覆盖成员可见、非成员拒绝、owner 可见邀请码、频道按 `position` 返回且不包含已删除频道。
- [ ] 3.5 实现域主频道创建/改名/删除接口与名称 1–32、域内唯一、位置追加、`channel_id` 不变、非域主 403、重复名 409；测试覆盖每个场景及数据库状态无副作用。
- [ ] 3.6 实现 LiveKit RoomService 在线成员查询（`ws/wss`→`http/https`、`list_rooms`/`list_participants`、短超时降级），测试覆盖有参与者返回身份昵称、空频道、LiveKit 不可用时仍返回完整频道列表。
- [ ] 3.7 实现频道删除时 best-effort 调用 LiveKit `delete_room`；在有本地 LiveKit 的集成测试中验证删除后频道不可用且在线成员被断开，LiveKit 不可用不影响数据库删除。
- [ ] 3.8 实现域管理接口 `PATCH /domains/{domain_id}`、`POST /domains/{domain_id}/invite/rotate`、`DELETE /domains/{domain_id}`：域名 1–32 校验、轮换使旧邀请码失效、删除事务级联成员与频道并 best-effort 关闭域内 LiveKit 房间；测试覆盖成功、非域主 403、无权限无副作用、删除后访问返回 403/404。
- [ ] 3.9 实现 `POST /domains/{domain_id}/leave`：普通成员删除自己的成员关系，域主返回 400/409，非成员返回 403/404；测试覆盖退出后域列表/详情/`/token` 失去访问且其他成员不受影响。
- [ ] 3.10 实现基于 `ConnectInfo` 的按 IP 限流中间件/辅助层，覆盖注册、加入域与 `/token`，使用测试可配置的低阈值验证超限返回 429 且不产生用户、成员关系或令牌。

## 4. `/token` 改造

- [ ] 4.1 将 `token.rs` 的输入校验改为 `channel_id`，移除请求体昵称与随机 identity，`issue_token` 使用 `AuthUser.user_id` 与昵称签发限定房间 JWT；单元测试覆盖稳定 identity、昵称来自资料、12 小时 TTL、授权声明与频道绑定。
- [ ] 4.2 在 `http.rs` 中为 `POST /token` 接入 Bearer 鉴权、频道存在性与 `JoinVoice` 权限检查，返回 400/401/403/404 对应错误且失败不签发令牌；HTTP 测试覆盖旧版 `{room,nickname}` 匿名请求返回 401。
- [ ] 4.3 更新服务端启动/路由测试，验证令牌签发、响应不泄露 `LIVEKIT_API_SECRET`、限流与数据库状态隔离。

## 5. 客户端本机存储、HTTP 与本地音量偏好

- [ ] 5.1 新增本机身份存储 trait 与 Windows 凭据管理器实现（`CredWriteW`/`CredReadW`/`CredDeleteW`），资料文件保存 `%LOCALAPPDATA%\nbspeak\profile.json`，写入顺序与缺失清理逻辑明确；使用内存假实现做单元测试，不触碰真实系统凭据。
- [ ] 5.2 新增成员音量本地偏好存储（`%LOCALAPPDATA%\nbspeak\audio_prefs.json`，`user_id -> 0..=200`，默认 100），增加加载/保存/损坏回退单元测试，验证切换频道和重建应用状态后仍保留、不写服务端、不影响凭证/资料文件。
- [ ] 5.3 更新 `session/token_client.rs`：请求体改为 `{channel_id}` 并携带 `Authorization: Bearer`，新增 401/403/404 分类与可读错误；测试覆盖请求头与请求体、401、403/404、超时与不泄露凭证。
- [ ] 5.4 重构 `session/runner.rs` 的 `SessionHandle::spawn/try_spawn` 与 `run_session` 为接收凭证与 `channel_id`，移除昵称参数；更新相关单元测试与本地假服务测试，验证成功、失败、离开与令牌请求路径。
- [ ] 5.5 将 `SessionHandle`/桥接层错误路径接入 401 身份失效事件（或可区分结束原因），验证客户端能识别身份失效并清理状态。
- [ ] 5.6 新增客户端剪贴板抽象 trait 与 Windows 系统剪贴板实现（复制文本、失败返回可读错误），测试使用内存假实现，不触碰真实系统剪贴板；验证域主复制邀请码与复制频道名文本内容正确。

## 6. 音频增益、连接质量与会话命令

- [ ] 6.1 扩展 `audio/playback.rs::Mixer` 支持每源线性增益（0.0..=2.0）与整体 master 增益（0.0..=1.0），在 `mix_into` 中先应用成员增益再应用整体增益并保持 `clamp(-1,1)`；单元测试覆盖单源/多源独立增益、200% 削波不回绕、0% 静音、缓冲/耗尽行为不变。
- [ ] 6.2 扩展 `PlaybackLink` 按 `user_id` 保存成员增益：新音轨自动应用本地偏好、`set_member_volume` 更新该成员全部轨道、重连/新音轨继承、离开/清空清理；单元测试覆盖同成员多轨、不同成员隔离、重连继承与清理。
- [ ] 6.3 在 `SessionCommand`/`SessionHandle` 增加 `SetMasterVolume`、`SetMemberVolume { user_id, volume }`、`SetLocalName(String)` 并在会话循环全阶段处理；测试覆盖加入前/后命令、离开与连接失败路径不悬挂。
- [ ] 6.4 在 `session/snapshot.rs` 与 `runner.rs` 接入 LiveKit 连接质量：初始读取 `local_participant().connection_quality()`，处理 `RoomEvent::ConnectionQualityChanged` 仅更新本机身份，快照携带 `ConnectionQuality`；单元测试覆盖优秀/良好/较差/中断/未知以及重连状态派生。
- [ ] 6.5 将 UI 的成员音量偏好传入会话初始化并随滑块变更持久化+下发，整体音量默认 100 且每次新语音会话重置；测试验证变更即时生效、切换频道/重启保留成员音量、离开会话整体音量恢复 100、麦克风发送不受播放音量影响。

## 7. 客户端三页 UI：身份设置页、双栏主页面、设置页

- [ ] 7.1 扩展 `Page`/`UiState` 为 `IdentitySetup`/`Main`/`Settings`（移除独立房间页），保存活动会话、当前域/频道、主页面状态、设置页状态、整体音量与成员音量偏好；纯状态单元测试覆盖页面路由、双击加入/切换/失败、401 清理、离开频道、设置页打开不中断会话。
- [ ] 7.2 实现身份设置页视图：仅保留产品名、昵称输入、创建按钮、提交中状态与简短字段错误，不显示副标题/介绍/操作说明；测试覆盖默认渲染、非法输入不请求、成功进入主页面、慢请求期间按钮禁用与错误恢复。
- [ ] 7.3 实现双栏主页面左栏：约 64px 宽域头像列表（域名首字符 Unicode 大写、选中高亮、点击切换）、底部 `+` 创建/加入域入口与设置入口；测试覆盖 `nbspeak`→`N`、`开黑基地`→`开`、切换域、空状态创建/邀请码加入。
- [ ] 7.4 实现双栏主页面右栏频道区：按顺序展示所有频道与所有频道成员、空频道状态、域主邀请码及新建/改名/删除入口、普通成员隐藏管理入口、当前频道高亮；测试覆盖频道/成员渲染、轮询刷新（包括语音中刷新其他频道）、失败保留页面可重试、离开主页面停止轮询。
- [ ] 7.5 实现频道双击进入（Rune `El::on_double_press`）：双击频道请求令牌并留在主页面，双击当前频道无操作，语音中双击其他频道先离开再进入，加入中禁用重复操作，403/404/连接失败留在主页面显示原因，401 回身份设置页；UI 测试覆盖所有交互转换。
- [ ] 7.6 实现主页面底部高控制栏：当前昵称、连接质量映射（未连接/重连中/优秀/良好/较差/中断）、带喇叭图标的整体音量滑块、带麦克风图标的静音键、带退出图标的离开按钮；未加入时禁用静音与离开；使用 `IconButton`/`icon` 与本地 SVG `Icon` 补足图标并提供无障碍标签；测试覆盖各状态与按钮行为。
- [ ] 7.7 实现当前频道成员实时状态与成员音量 UI：本机“我”、静音标记、说话高亮、远端成员喇叭图标展开 0%–200%（步长 10%）滑块并显示当前百分比，调整更新本地偏好并下发会话；测试覆盖展开/收起、滑块范围、持久化调用与不同成员互不影响。
- [ ] 7.8 实现主页面警告/错误/原因提示区（降噪不可用、麦克风不可用、输出设备不可用、重连中、离开/断开原因），保持多条去重显示；测试覆盖多条共存与重连派生警告。
- [ ] 7.9 实现设置页：顶部返回主页面按钮（保留选中域与会话）、身份区昵称输入+保存（调用 `PATCH /identity/me`、更新本地资料与页面显示、语音中发送 `SetLocalName`、非法输入拦截、失败/401 处理）、重置本机身份二次确认（离开语音、撤销凭证、清空本地并回身份设置页）、麦克风区电平表+噪声门限滑块（复用现有阈值原子量、不跨重启保留）、更新区版本号+手动检查更新按钮+简短状态（语音中禁用并仅显示“语音中”，不显示长句提示）；UI 测试覆盖各区域与交互。
- [ ] 7.10 实现域头像与频道行右键 context menu（Rune `on_secondary_press` + `context_menu`/`Menu`）：按角色/当前频道状态展示相应菜单项，互斥显示与点击外部/Escape/选择关闭；复制域名/频道名/邀请码（邀请码仅域主）写入剪贴板并显示已复制反馈；重命名域/频道、新建频道、重置邀请码、删除频道、删除域、退出域操作接入对应 API 并实现二次确认/输入校验/错误提示/401 处理；验证域删除或退出时清理当前语音、重命名后左栏首字母和标题更新、删除当前频道后恢复未连接；UI 测试覆盖域主/成员菜单差异、确认取消、失败与身份失效。
- [ ] 7.11 统一简洁文案与 UI/UX 审计：检查身份设置页、主页面、设置页、右键菜单、确认弹层与 toast，移除所有说明性段落、副标题、操作提示语和手册式文本，只保留必要标签/当前值/简短状态/简短错误/动作文字；空状态只用操作按钮/占位，图标按钮提供 accessibility label/tooltip，破坏性确认只含短标题与取消/确认按钮；测试/场景断言页面不包含操作提示类文本并覆盖禁用/高亮/加载/复制反馈状态。
- [ ] 7.12 更新 `ui/mod.rs` 的 `SCENES`：移除 `join-*`/`room-*`，新增 `identity-setup`、`home-empty`、`home-channels`、`home-owner`、`home-in-voice`、`home-speaking`、`home-muted`、`home-denoise-warn`、`home-reconnecting`、`settings-default`；运行单元测试与全部场景 `--snap`/`--tree` 验证输出非空且关键元素存在。
- [ ] 7.13 在 `main.rs` 初始化流程加载真实身份存储与音量偏好，确保 `--snap`/单测默认不读取真实凭据或偏好；验证 `--selfcheck` 仍通过。

## 8. 部署与文档

- [ ] 8.1 更新 `deploy/nbspeak-server.container` 增加 `/var/lib/nbspeak/data` 可写卷，并记录服务器侧需同步 quadlet、创建数据目录与 `DATA_DIR` 的部署步骤；验证 Podman 容器可写入该目录。
- [ ] 8.2 更新 `README.md` 中事实性的环境变量表（新增 `DATA_DIR`）、本地开发栈与 `/identity/*`（含 `PATCH /identity/me`）、`/domains/*`、`/token` 的 curl 示例；保持 README 风格，只写事实说明，不加入手册、验收清单、已知限制或功能叙述；逐条验证文档命令可执行。
- [ ] 8.3 检查 `.gitignore` 忽略本地开发 `data/` 数据库目录及临时数据库文件，验证工作区不会出现未跟踪数据库文件。

## 9. 集成验证与回归

- [ ] 9.1 更新 `runner.rs` 中依赖昵称的集成测试为“注册设备身份 → 创建域/频道 → 进入频道”，并让双会话、改名、重连、麦克风、播放测试全部在新协议下通过；验证 `NBSPEAK_SKIP_HEAVY_TESTS` 下快速测试仍通过。
- [ ] 9.2 增加端到端集成验证：两个用户注册、一人建域/新建并邀请另一人加入、双方进入同一频道、非成员进频道被拒、双击切换与频道删除后在线成员留在主页面显示原因；验证本地服务端 + LiveKit 栈通过。
- [ ] 9.3 增加音频/质量集成验证：成员音量按 `user_id` 跨频道/重建状态保留并只影响目标成员、整体音量重置、LiveKit 连接质量事件能更新主页面底部控制栏、设置页改名同步到当前房间。
- [ ] 9.4 增加域管理端到端验证：域主重命名域、轮换邀请码使旧码失效、删除频道/删除域后在线成员留在主页面并刷新；普通成员退出域离开语音且无法再进入；验证本地服务端 + LiveKit 栈通过。
- [ ] 9.5 运行 `cargo test --workspace`、`cargo build --workspace --release` 并确认全部通过且无新增警告。
- [ ] 9.6 运行 Rune `check`（如项目已有命令）与全部 `--snap`、`--tree`、`--selfcheck` 检查，清理生成的临时截图与测试数据库文件。
- [ ] 9.7 运行 `openspec validate device-identity-voice-channels --strict`，确认 proposal、delta specs、design、tasks 全部通过校验。
