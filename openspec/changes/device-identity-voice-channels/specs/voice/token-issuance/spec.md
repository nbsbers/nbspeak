# Spec Delta

## MODIFIED Requirements

### Requirement: 处理加入令牌请求

服务端 SHALL 提供 `POST /token` 接口，要求请求携带 `Authorization: Bearer <token>`，并接收 JSON 请求体 `{ "channel_id": string }`。凭证合法且用户对目标语音频道具备加入权限时 MUST 返回 HTTP 200 与 JSON `{ "url": string, "token": string }`，其中 `url` 为可连接的 LiveKit WebSocket 地址，`token` 为可加入指定频道的 JWT。未认证返回 401，请求体非法返回 400，均不得签发令牌。

#### Scenario: 合法请求返回连接信息
- **WHEN** 已认证且属于目标域的成员向 `POST /token` 提交有效的 `channel_id`
- **THEN** 服务端返回 HTTP 200，响应体包含配置的 LiveKit `url` 与三段式 JWT `token`

#### Scenario: 未认证或旧版匿名请求被拒绝
- **WHEN** 客户端未携带 `Authorization`（包括提交旧版 `{ "room", "nickname" }`）或携带无效 Bearer 凭证请求 `POST /token`
- **THEN** 服务端返回 HTTP 401 与包含 `error` 字段的 JSON，且不返回令牌

#### Scenario: 请求体不是合法 JSON
- **WHEN** 客户端发送无法解析的 JSON、缺少 `channel_id` 或 `channel_id` 为空白的请求体
- **THEN** 服务端返回 HTTP 400 与包含 `error` 字段的 JSON，且不返回令牌

### Requirement: 限定令牌的权限、身份与期限

签发的 JWT MUST 使用服务端配置的 API key 与 secret 签名，授权 MUST 只允许加入目标 `channel_id` 对应房间、发布音频、订阅音频并禁止发布数据。令牌 MUST 包含等于请求用户稳定 `user_id` 的成员标识、等于用户资料中昵称的显示名称，以及自签发时刻起 12 小时的有效期。

#### Scenario: 令牌仅能加入指定房间
- **WHEN** 使用签发的令牌连接媒体服务
- **THEN** 令牌校验通过，且其中的房间授权与请求的 `channel_id` 完全一致

#### Scenario: 令牌不允许数据发布
- **WHEN** 检查签发令牌的授权声明
- **THEN** 发布音频与订阅音频权限为允许，数据发布权限为禁止

#### Scenario: 每次加入获得独立身份
- **WHEN** 两个不同用户分别请求各自有权限频道的令牌
- **THEN** 两枚令牌的成员标识不同，且分别等于各自请求用户的 `user_id`，显示名称均为各自用户资料中的昵称

#### Scenario: 同一用户重复加入保持身份稳定
- **WHEN** 同一用户对同一频道连续提交两次令牌请求
- **THEN** 两次签发的令牌成员标识都等于该用户的 `user_id`，显示名称都等于用户资料中的昵称

#### Scenario: 令牌在 12 小时后过期
- **WHEN** 检查签发令牌的过期时间声明
- **THEN** 过期时间与签发时间的差值为 12 小时

### Requirement: 服务端配置与启动

服务端 MUST 从环境变量读取 `LIVEKIT_URL`、`LIVEKIT_API_KEY`、`LIVEKIT_API_SECRET`、`BIND_ADDR` 与 `DATA_DIR`，未设置时使用开发默认值 `ws://127.0.0.1:7880`、`devkey`、`secret`、`127.0.0.1:8787` 与当前目录下的 `data`。启动时 MUST 校验绑定地址和 LiveKit 地址合法并完成 SQLite 打开与迁移；绑定失败、地址非法或数据库初始化失败时 MUST 输出明确错误并以非零状态退出。

#### Scenario: 零配置本地启动
- **WHEN** 未设置任何环境变量启动服务端
- **THEN** 服务端监听 `127.0.0.1:8787`，使用开发默认值签发令牌与返回 `ws://127.0.0.1:7880`，并在 `data` 目录初始化数据库

#### Scenario: 局域网地址可配置
- **WHEN** 设置 `LIVEKIT_URL=ws://192.168.1.20:7880`、`BIND_ADDR=0.0.0.0:8787` 与 `DATA_DIR` 后启动
- **THEN** 令牌响应中的 `url` 等于配置值，服务端监听所有网卡的 `8787` 端口，数据库文件位于配置的 `DATA_DIR`

#### Scenario: 非法配置快速失败
- **WHEN** 设置 `LIVEKIT_URL=http://example.com` 或绑定已被占用的地址后启动
- **THEN** 服务端输出明确错误并以非零状态退出

#### Scenario: 数据库不可用快速失败
- **WHEN** `DATA_DIR` 指向不可写路径或数据库迁移失败时启动
- **THEN** 服务端输出明确错误并以非零状态退出，不监听绑定地址

## ADDED Requirements

### Requirement: 校验目标语音频道与成员权限

服务端 MUST 校验 `channel_id` 对应数据库中存在的语音频道，并要求请求用户是该频道所属域的成员。频道不存在或已被删除时 MUST 返回 HTTP 404；用户不是该域成员时 MUST 返回 HTTP 403；两种失败均 MUST NOT 签发令牌。

#### Scenario: 不存在的频道返回 404
- **WHEN** 已认证用户使用不存在的或已被删除的 `channel_id` 请求 `POST /token`
- **THEN** 服务端返回 HTTP 404 与包含 `error` 字段的 JSON，且不返回令牌

#### Scenario: 非域成员无法进入频道
- **WHEN** 已认证但不是频道所属域成员的用户请求 `POST /token` 进入该频道
- **THEN** 服务端返回 HTTP 403 与包含 `error` 字段的 JSON，且不返回令牌

## REMOVED Requirements

### Requirement: 校验房间名与昵称

**Reason**: 房间名由任意字符串改为受权限约束的 `channel_id`，昵称改为从服务端用户资料读取，客户端不能再在令牌请求中指定昵称或任意房间。

**Migration**: 客户端先调用 `POST /identity/register` 获取设备凭证，再携带 `Authorization: Bearer` 与 `{ "channel_id" }` 请求 `POST /token`；旧版请求直接返回 401，不做兼容。
