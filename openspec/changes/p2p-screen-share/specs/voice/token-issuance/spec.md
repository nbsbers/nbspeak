# Spec Delta

## MODIFIED Requirements

### Requirement: 处理加入令牌请求

服务端 SHALL 提供 `POST /token` 接口，要求请求携带 `Authorization: Bearer <token>`，并接收 JSON 请求体 `{ "channel_id": string }`。凭证合法且用户对目标语音频道具备加入权限时 MUST 返回 HTTP 200 与 JSON `{ "url": string, "token": string, "ice_servers": [{ "urls": [string] }] }`，其中 `url` 为可连接的 LiveKit WebSocket 地址，`token` 为可加入指定频道的 JWT，`ice_servers` 为用于 P2P 屏幕共享的 STUN 服务器列表。未认证返回 401，请求体非法返回 400，均不得签发令牌。

#### Scenario: 合法请求返回连接信息
- **WHEN** 已认证且属于目标域的成员向 `POST /token` 提交有效的 `channel_id`
- **THEN** 服务端返回 HTTP 200，响应体包含配置的 LiveKit `url`、三段式 JWT `token` 与 STUN `ice_servers` 数组

#### Scenario: 响应包含配置的 STUN 服务器
- **WHEN** 服务端配置了 `STUN_URLS` 且已认证用户请求合法频道令牌
- **THEN** 响应体 `ice_servers` 中按配置返回对应 `urls` 的 STUN 地址对象，且不包含 TURN 地址或凭据

#### Scenario: 未认证或旧版匿名请求被拒绝
- **WHEN** 客户端未携带 `Authorization`（包括提交旧版 `{ "room", "nickname" }`）或携带无效 Bearer 凭证请求 `POST /token`
- **THEN** 服务端返回 HTTP 401 与包含 `error` 字段的 JSON，且不返回令牌

#### Scenario: 请求体不是合法 JSON
- **WHEN** 客户端发送无法解析的 JSON、缺少 `channel_id` 或 `channel_id` 为空白的请求体
- **THEN** 服务端返回 HTTP 400 与包含 `error` 字段的 JSON，且不返回令牌

## ADDED Requirements

### Requirement: 限定令牌的权限、身份、期限与数据发布

签发的 JWT MUST 使用服务端配置的 API key 与 secret 签名，授权 MUST 只允许加入目标 `channel_id` 对应房间、发布音频、订阅音频并允许发布数据（用于同频道屏幕共享信令）。令牌 MUST 包含等于请求用户稳定 `user_id` 的成员标识、等于用户资料中昵称的显示名称，以及自签发时刻起 12 小时的有效期。

#### Scenario: 令牌仅能加入指定房间
- **WHEN** 使用签发的令牌连接媒体服务
- **THEN** 令牌校验通过，且其中的房间授权与请求的 `channel_id` 完全一致

#### Scenario: 令牌允许音频与屏幕共享信令数据
- **WHEN** 检查签发令牌的授权声明
- **THEN** 发布音频、订阅音频与发布数据权限均为允许，令牌不授予其他房间权限

#### Scenario: 每次加入获得独立身份
- **WHEN** 两个不同用户分别请求各自有权限频道的令牌
- **THEN** 两枚令牌的成员标识不同，且分别等于各自请求用户的 `user_id`，显示名称均为各自用户资料中的昵称

#### Scenario: 同一用户重复加入保持身份稳定
- **WHEN** 同一用户对同一频道连续提交两次令牌请求
- **THEN** 两次签发的令牌成员标识都等于该用户的 `user_id`，显示名称都等于用户资料中的昵称

#### Scenario: 令牌在 12 小时后过期
- **WHEN** 检查签发令牌的过期时间声明
- **THEN** 过期时间与签发时间的差值为 12 小时

### Requirement: 配置并下发 STUN 服务器列表

服务端 MUST 从环境变量 `STUN_URLS` 读取逗号分隔的 STUN 地址列表（未设置默认为空），并可从 `STUN_BIND_ADDR` 读取可选的 UDP 监听地址（未设置默认不监听）。每个 `STUN_URLS` 条目 MUST 为合法的 `stun:` URL 且包含主机与端口；配置非法或 STUN 监听绑定失败时 MUST 在启动阶段输出明确错误并以非零状态退出。启用 `STUN_BIND_ADDR` 时服务端 MUST 在该 UDP 地址响应 STUN Binding 请求；`/token` 返回的 `ice_servers` MUST 与 `STUN_URLS` 一致。

#### Scenario: 配置多个 STUN 地址
- **WHEN** 服务端以 `STUN_URLS=stun:stun.example.com:3478,stun:1.2.3.4:3478` 启动并签发令牌
- **THEN** 令牌响应 `ice_servers` 包含对应的 STUN 地址，客户端可据此进行 NAT 穿透

#### Scenario: 未配置 STUN 地址
- **WHEN** 服务端未设置 `STUN_URLS` 与 `STUN_BIND_ADDR` 并签发令牌
- **THEN** 服务端不监听 STUN 地址，令牌响应仍返回 200 且 `ice_servers` 为空数组

#### Scenario: 启用内置 STUN 监听
- **WHEN** 服务端配置 `STUN_BIND_ADDR=0.0.0.0:3478` 启动，客户端向该 UDP 地址发送合法 STUN Binding 请求
- **THEN** 服务端返回包含客户端映射地址的 Binding 成功响应，且不影响 `/token` HTTP 服务

#### Scenario: 非法 STUN 地址快速失败
- **WHEN** 服务端配置了缺少 `stun:` 协议前缀、缺少主机或端口的 `STUN_URLS`，或 `STUN_BIND_ADDR` 不是合法地址/端口已被占用并启动
- **THEN** 服务端输出明确错误并以非零状态退出，不监听 HTTP 端口

## REMOVED Requirements

### Requirement: 限定令牌的权限、身份与期限

**Reason**: 同频道屏幕共享信令需要客户端发布 LiveKit 可靠数据消息，原授权禁止发布数据；令牌授权同时改为绑定稳定 `user_id` 与 `channel_id`。

**Migration**: 服务端改为签发允许发布数据的 JWT，并由新增的“限定令牌的权限、身份、期限与数据发布”与修改后的“处理加入令牌请求”约束；旧客户端只使用音频权限，不依赖数据发布禁止条件。
