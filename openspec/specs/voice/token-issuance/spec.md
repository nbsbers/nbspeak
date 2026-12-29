# voice/token-issuance Specification

## Purpose

为桌面客户端提供自托管的 LiveKit 房间令牌签发能力：校验加入请求，以服务端持有的密钥签发限定房间、权限和期限的 JWT，让客户端无需接触 API secret 即可加入语音房间。

## Requirements

### Requirement: 处理加入令牌请求

服务端 SHALL 提供 `POST /token` 接口，接收 JSON 请求体 `{ "room": string, "nickname": string }`。请求合法时 MUST 返回 HTTP 200 与 JSON 响应体 `{ "url": string, "token": string }`，其中 `url` 为可连接的 LiveKit WebSocket 地址，`token` 为可加入指定房间的 JWT。

#### Scenario: 合法请求返回连接信息
- **WHEN** 客户端向 `POST /token` 提交非空且未超长的房间名与昵称
- **THEN** 服务端返回 HTTP 200，响应体包含非空 `url` 与三段式 JWT `token`

#### Scenario: 请求体不是合法 JSON
- **WHEN** 客户端发送无法解析的 JSON 或缺少 `room`、`nickname` 字段的请求体
- **THEN** 服务端返回 HTTP 400 与包含 `error` 字段的 JSON，且不返回令牌

### Requirement: 校验房间名与昵称

服务端 MUST 对 `room` 与 `nickname` 去除首尾空白后校验：两者均为非空字符串，房间名长度不超过 32 个字符，昵称长度不超过 24 个字符。任一条件不满足时 MUST 返回 HTTP 400 与可读错误信息，且 MUST NOT 签发令牌。

#### Scenario: 空白输入被拒绝
- **WHEN** 请求中的房间名或昵称仅包含空白字符
- **THEN** 服务端返回 HTTP 400，响应不包含令牌

#### Scenario: 超长输入被拒绝
- **WHEN** 房间名超过 32 个字符或昵称超过 24 个字符
- **THEN** 服务端返回 HTTP 400，响应不包含令牌

#### Scenario: 首尾空白被裁剪
- **WHEN** 请求的房间名或昵称带有首尾空白且裁剪后符合长度要求
- **THEN** 签发的令牌使用裁剪后的房间名或昵称

### Requirement: 限定令牌的权限、身份与期限

签发的 JWT MUST 使用服务端配置的 API key 与 secret 签名，并包含以下授权：仅可加入请求指定的房间、允许发布音频、允许订阅音频、不允许发布数据。令牌 MUST 包含每次请求唯一的成员标识、等于昵称的显示名称，以及自签发时刻起 12 小时的有效期。

#### Scenario: 令牌仅能加入指定房间
- **WHEN** 使用签发的令牌连接媒体服务
- **THEN** 令牌校验通过，且其中的房间授权与请求的房间名完全一致

#### Scenario: 令牌不允许数据发布
- **WHEN** 检查签发令牌的授权声明
- **THEN** 发布音频与订阅音频权限为允许，数据发布权限为禁止

#### Scenario: 每次加入获得独立身份
- **WHEN** 使用相同房间名和昵称连续提交两次令牌请求
- **THEN** 两次签发的令牌具有不同的成员标识，且均以该昵称作为显示名称

#### Scenario: 令牌在 12 小时后过期
- **WHEN** 检查签发令牌的过期时间声明
- **THEN** 过期时间与签发时间的差值为 12 小时

### Requirement: 服务端配置与启动

服务端 MUST 从环境变量读取 `LIVEKIT_URL`、`LIVEKIT_API_KEY`、`LIVEKIT_API_SECRET` 与 `BIND_ADDR`，未设置时分别使用开发默认值 `ws://127.0.0.1:7880`、`devkey`、`secret`、`127.0.0.1:8787`。启动时 MUST 校验绑定地址合法；绑定失败或 `LIVEKIT_URL` 不是合法的 `ws://` 或 `wss://` 地址时 MUST 以非零状态退出并输出明确错误，不得带病运行。

#### Scenario: 零配置本地启动
- **WHEN** 未设置任何环境变量启动服务端
- **THEN** 服务端监听 `127.0.0.1:8787`，并使用开发默认值签发令牌与返回 `ws://127.0.0.1:7880`

#### Scenario: 局域网地址可配置
- **WHEN** 设置 `LIVEKIT_URL=ws://192.168.1.20:7880` 与 `BIND_ADDR=0.0.0.0:8787` 后启动
- **THEN** 令牌响应中的 `url` 等于配置值，且服务端监听所有网卡的 `8787` 端口

#### Scenario: 非法配置快速失败
- **WHEN** 设置 `LIVEKIT_URL=http://example.com` 或绑定已被占用的地址后启动
- **THEN** 服务端输出明确错误并以非零状态退出

### Requirement: 保护 API secret

服务端 MUST NOT 在 HTTP 响应体、错误信息或日志中输出 `LIVEKIT_API_SECRET` 的值；客户端只能获得 JWT 与连接地址。服务端对令牌请求的校验失败 MUST 返回通用错误描述，不得回显密钥或签名细节。

#### Scenario: 响应与错误不泄露密钥
- **WHEN** 分别发起合法请求与非法请求
- **THEN** 两次响应体与错误信息均不包含所配置的 API secret 字符串

#### Scenario: 服务端日志不泄露密钥
- **WHEN** 服务端处理请求并在启动、成功签发、校验失败和异常退出时输出日志
- **THEN** 日志中不出现所配置的 API secret 字符串
