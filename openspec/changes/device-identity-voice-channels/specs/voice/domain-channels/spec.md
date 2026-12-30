# Spec Delta

## Purpose

提供类似 Discord 的域与语音频道组织能力：已认证用户可以创建域、通过邀请码加入域、查看域内语音频道和实时在线成员，域主可创建、改名和删除频道；服务端通过集中式权限规则约束所有域、频道和语音加入操作。

## ADDED Requirements

### Requirement: 创建域并查看已加入的域

服务端 SHALL 提供需 Bearer 鉴权的 `POST /domains`，接收 `{ "name": string }`；域名去除首尾空白后 MUST 为 1 至 32 个 Unicode 标量，非法时返回 HTTP 400 且不创建域。合法时 MUST 创建域、为创建者写入 `owner` 成员关系并返回 HTTP 200 与域信息（含 `domain_id`、`name`、`role`、`is_owner` 和 `invite_code`）。`GET /domains` MUST 只返回当前用户加入的域。

#### Scenario: 创建者成为域主并看到新域
- **WHEN** 已认证用户提交 `POST /domains` `{ "name": " 开黑基地 " }`
- **THEN** 服务端返回 HTTP 200，`name` 为 `开黑基地`、`is_owner` 为 true、`role` 为 `owner` 且包含非空 `invite_code`；随后 `GET /domains` 包含该域

#### Scenario: 非法域名被拒绝
- **WHEN** 请求域名为空白、超过 32 个字符或请求体不是合法 JSON/缺少 `name`
- **THEN** 服务端返回 HTTP 400 与包含 `error` 字段的 JSON，且不创建域或成员关系

#### Scenario: 未认证请求被拒绝
- **WHEN** 未携带有效 Bearer 凭证请求 `GET /domains` 或 `POST /domains`
- **THEN** 服务端返回 HTTP 401 且不返回域数据

### Requirement: 通过邀请码加入域

服务端 SHALL 提供需 Bearer 鉴权的 `POST /domains/join`，接收 `{ "invite_code": string }`。邀请码有效时 MUST 将当前用户加入目标域并返回域信息；已是成员时 MUST 保持幂等且不重复创建成员关系。邀请码无效时 MUST 返回 HTTP 400 或 404 与可读 `error`，且不创建成员关系。域的 `invite_code` 仅域主可见，普通成员查看域详情时 MUST NOT 返回邀请码。

#### Scenario: 使用邀请码加入域
- **WHEN** 已认证用户向 `POST /domains/join` 提交有效邀请码
- **THEN** 服务端返回 HTTP 200 与目标域信息，该用户随后能在 `GET /domains` 与域详情中看到该域及其频道

#### Scenario: 重复加入保持幂等
- **WHEN** 已是域成员的用户再次提交同一邀请码
- **THEN** 服务端返回成功且域成员关系不重复、不报错

#### Scenario: 无效邀请码被拒绝
- **WHEN** 用户提交不存在或为空的邀请码
- **THEN** 服务端返回 HTTP 400 或 404 与 `error` 字段，且用户未加入任何新域

#### Scenario: 普通成员看不到邀请码
- **WHEN** 普通成员请求 `GET /domains/{domain_id}`
- **THEN** 响应不包含 `invite_code` 或该字段为空，而域主请求同一域详情时可以看到邀请码

#### Scenario: 非成员无法查看域
- **WHEN** 已认证用户请求自己未加入的域的 `GET /domains/{domain_id}`
- **THEN** 服务端返回 HTTP 403 或 404，且不返回频道列表或邀请码

### Requirement: 域主管理语音频道

服务端 SHALL 提供域主创建、改名和删除语音频道：`POST /domains/{domain_id}/channels { "name" }`、`PATCH /channels/{channel_id} { "name" }`、`DELETE /channels/{channel_id}`。频道名去除首尾空白后 MUST 为 1 至 32 个 Unicode 标量且在域内唯一；创建时 MUST 生成不可变 `channel_id` 并追加到排序末尾；改名 MUST 保持 `channel_id` 不变；删除 MUST 移除频道元数据并尽力关闭同名 LiveKit 房间。非域主调用 MUST 返回 403 且不改变数据。

#### Scenario: 域主创建频道并排在末尾
- **WHEN** 域主请求创建名称合法的频道
- **THEN** 服务端返回 HTTP 200 与新频道 `channel_id`，其 `position` 大于该域已有频道，频道列表按 `position` 排序包含它

#### Scenario: 非法或重复频道名被拒绝
- **WHEN** 域主提交空白、超过 32 字符的名称，或提交该域已存在的频道名
- **THEN** 服务端返回 HTTP 400 或 409 与 `error` 字段，且不新增或修改频道

#### Scenario: 改名保持 channel_id 不变
- **WHEN** 域主将频道改名为新名称
- **THEN** 响应与频道列表中的 `channel_id` 不变、`name` 更新为新名称

#### Scenario: 删除频道后不可再加入
- **WHEN** 域主删除一个频道
- **THEN** 该频道从域频道列表消失，之后使用其 `channel_id` 请求 `/token` 返回 404，在线成员被尽力断开

#### Scenario: 非域主无法管理频道
- **WHEN** 普通成员或非成员尝试创建、改名或删除频道
- **THEN** 服务端返回 HTTP 403 且域内频道保持不变

### Requirement: 展示频道及基于 LiveKit 的在线成员

服务端 SHALL 在域成员请求 `GET /domains/{domain_id}` 时返回按 `position` 排序的频道列表；每个频道的在线成员 MUST 复用 LiveKit RoomService 按 `channel_id` 对应房间查询，返回参与者的 `user_id` 与昵称。LiveKit 查询失败时 MUST 仍返回 HTTP 200 与频道列表，相关频道在线成员视为空，不得因实时查询失败阻断查看频道。

#### Scenario: 返回频道与当前在线成员
- **WHEN** 域成员请求域详情且某频道在 LiveKit 中有在线参与者
- **THEN** 响应包含该频道及参与者的 `user_id` 与昵称，空频道返回空参与者列表

#### Scenario: LiveKit 不可用时频道列表降级
- **WHEN** 域成员请求域详情但 LiveKit RoomService 无法连接
- **THEN** 服务端仍返回 HTTP 200 与完整频道列表，所有频道 `participants` 为空

### Requirement: 集中式权限校验

所有域、频道和 `/token` 操作 MUST 通过服务端统一权限判断按成员角色授权：`member` 具备查看域与加入域内语音频道的权限，`owner` 额外具备管理频道与管理域的权限；未授权请求 MUST 返回 401、403 或 404，且不改变数据、不签发令牌。

#### Scenario: 成员可以查看并加入语音频道
- **WHEN** `member` 角色用户查看已加入域并携带有效凭证请求进入域内频道
- **THEN** 服务端允许查看域详情并为其签发该频道的令牌

#### Scenario: 成员不能管理频道或域
- **WHEN** `member` 角色用户尝试创建/改名/删除频道或修改域信息
- **THEN** 服务端返回 HTTP 403 且不产生任何数据变更

#### Scenario: 非成员不能查看域或进入频道
- **WHEN** 已认证但不是域成员的用户请求域详情或使用域内 `channel_id` 请求 `/token`
- **THEN** 服务端返回 HTTP 403 或 404，且不返回频道数据、不签发令牌

### Requirement: 客户端域与频道主页

身份就绪后，客户端 MUST 显示域/频道主页：展示已加入域列表、创建域和输入邀请码加入域的入口，选择域后展示按顺序排列的语音频道及在线成员。域主 MUST 能看到邀请码和创建、改名、删除频道操作，普通成员 MUST 看不到这些管理操作。主页停留期间客户端 MUST 定时刷新域详情以更新在线成员，进入语音房间后 MUST 停止该刷新；请求失败时 MUST 显示可读错误并保持页面可重试。

#### Scenario: 主页展示域、频道和在线成员
- **WHEN** 身份已就绪的用户进入主页并选择一个已加入的域
- **THEN** 页面显示该域名称、频道列表及每个频道的在线成员昵称，切换域后显示新域的数据

#### Scenario: 创建域与邀请码加入
- **WHEN** 用户在主页输入合法域名创建域，或输入有效邀请码加入域
- **THEN** 新域或加入的域出现在域列表中并可被选中查看频道

#### Scenario: 域主与普通成员看到不同管理入口
- **WHEN** 域主与普通成员分别选择同一个域
- **THEN** 域主页面显示邀请码及新建/改名/删除频道入口，普通成员页面不显示这些入口

#### Scenario: 定时刷新并在进入房间后停止
- **WHEN** 用户停留在域主页且另一成员随后进入某语音频道
- **THEN** 主页在后续定时刷新后显示该成员；用户进入语音房间后不再继续刷新主页数据

#### Scenario: 主页请求失败可重试
- **WHEN** 域列表或域详情请求失败
- **THEN** 客户端显示可读错误并保留现有页面，再次触发刷新或操作可以重试且不冻结界面
