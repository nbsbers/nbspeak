# Spec Delta

## Purpose

为桌面客户端提供基于设备凭证的稳定用户身份：首次使用时创建用户资料并签发长期凭证，后续加入语音频道复用同一 `user_id` 与昵称，并支持身份失效处理与主动重置。数据模型为后续账号密码、邮箱验证码等登录方式预留扩展空间，但本次不实现这些登录方式。

## ADDED Requirements

### Requirement: 创建设备身份

服务端 SHALL 提供 `POST /identity/register`，接收 JSON 请求体 `{ "nickname": string }`。昵称去除首尾空白后 MUST 为 1 至 24 个 Unicode 标量；合法请求 MUST 返回 HTTP 200 与 JSON `{ "user_id": string, "nickname": string, "token": string }`，其中 `user_id` 为稳定的非空用户标识，`nickname` 为裁剪后的昵称，`token` 为不可预测的不透明凭证。请求非法时 MUST 返回 HTTP 400 与 `error` 字段且不创建用户或凭证。

#### Scenario: 合法注册返回身份与凭证
- **WHEN** 客户端向 `POST /identity/register` 提交 `{ "nickname": " 小明 " }`
- **THEN** 服务端返回 HTTP 200，响应包含非空 `user_id`、裁剪后的 `nickname` 为 `小明` 以及非空 `token`

#### Scenario: 非法昵称或请求体被拒绝
- **WHEN** 请求昵称为空白、超过 24 个字符，或请求体不是合法 JSON/缺少 `nickname`
- **THEN** 服务端返回 HTTP 400 与包含 `error` 字段的 JSON，且不返回用户标识或凭证

### Requirement: 使用设备凭证查询当前身份

服务端 SHALL 提供 `GET /identity/me`，要求请求携带 `Authorization: Bearer <token>`。凭证有效时 MUST 返回 HTTP 200 与 JSON `{ "user_id": string, "nickname": string }`，且 `user_id` 与注册时一致；缺少凭证、凭证无效或已撤销时 MUST 返回 HTTP 401 与包含 `error` 字段的 JSON。

#### Scenario: 有效凭证返回当前身份
- **WHEN** 客户端携带注册返回的 `token` 请求 `GET /identity/me`
- **THEN** 服务端返回 HTTP 200，`user_id` 与注册时相同，`nickname` 与用户资料中的昵称一致

#### Scenario: 无效或缺失凭证返回 401
- **WHEN** 客户端未携带 `Authorization` 或携带伪造/已撤销的 `token` 请求 `GET /identity/me`
- **THEN** 服务端返回 HTTP 401 与包含 `error` 字段的 JSON

### Requirement: 撤销当前凭证并重置本机身份

服务端 SHALL 提供 `DELETE /identity/me`，要求携带 `Authorization: Bearer <token>`，成功时 MUST 撤销当前请求使用的凭证并返回 HTTP 200 与 `{ "ok": true }`；撤销后该凭证 MUST 无法再通过 `/identity/me` 或 `/token` 认证。客户端设置页的“重置本机身份”SHALL 先尽力调用该接口撤销旧凭证，再清除本机保存的凭证与用户资料，并回到身份设置状态。

#### Scenario: 撤销后凭证立即失效
- **WHEN** 客户端先调用 `DELETE /identity/me` 撤销凭证，再使用同一凭证请求 `GET /identity/me`
- **THEN** 删除接口返回 HTTP 200，后续请求返回 HTTP 401

#### Scenario: 重置本机身份后重新创建
- **WHEN** 用户点击“重置本机身份”后输入新昵称完成注册
- **THEN** 本机旧的 `user_id`、昵称与凭证被替换，新注册返回新的 `user_id` 与可用凭证

### Requirement: 修改当前用户昵称

服务端 SHALL 提供需 Bearer 鉴权的 `PATCH /identity/me`，接收 JSON `{ "nickname": string }`。昵称去除首尾空白后 MUST 为 1 至 24 个 Unicode 标量；合法时 MUST 更新当前用户昵称并返回 HTTP 200 与 `{ "user_id": string, "nickname": string }`，且 `user_id` 保持不变；非法昵称或请求体返回 HTTP 400 且不修改资料，缺少或无效凭证返回 HTTP 401。修改后 `GET /identity/me` 与后续 `/token` 使用的昵称 MUST 为新昵称。

#### Scenario: 修改昵称保持 user_id 不变
- **WHEN** 已认证用户向 `PATCH /identity/me` 提交 `{ "nickname": " 新昵称 " }`
- **THEN** 服务端返回 HTTP 200，`user_id` 与之前相同、`nickname` 为 `新昵称`，之后 `GET /identity/me` 与新签发令牌的显示名称均为新昵称

#### Scenario: 非法昵称或未认证被拒绝
- **WHEN** 请求昵称为空白、超过 24 个字符，或缺少有效 Bearer 凭证
- **THEN** 服务端返回 HTTP 400 或 401 且包含 `error` 字段，原昵称保持不变

### Requirement: 客户端保存并复用本机身份

客户端 SHALL 在首次注册成功后将凭证保存到 Windows 凭据管理器或 DPAPI 加密存储，并将 `user_id`、`nickname` 作为非敏感资料单独保存；凭证 MUST NOT 明文写入配置文件、日志或更新产物。后续启动时客户端 MUST 读取已保存凭证并直接进入域/频道主页，无需再次填写昵称；凭证缺失时 MUST 进入身份设置页。

#### Scenario: 重启后自动识别本机身份
- **WHEN** 用户首次注册成功后关闭并重新打开客户端
- **THEN** 客户端读取已保存的身份并显示当前昵称，不出现昵称设置输入框

#### Scenario: 首次启动进入身份设置
- **WHEN** 本机没有保存的凭证启动客户端
- **THEN** 客户端显示昵称输入框和创建身份按钮，不发起加入房间请求，也不显示域/频道主页

#### Scenario: 客户端错误提示不泄露凭证
- **WHEN** 注册请求失败或凭证读取失败
- **THEN** 客户端显示可读错误信息且错误文本、日志中不包含凭证原文

### Requirement: 处理身份失效与 401

客户端在请求 `/token` 或域/频道接口时收到 HTTP 401，MUST 清除本机保存的凭证并回到身份设置状态，同时显示可读提示；MUST NOT 自动静默创建新身份。身份失效时 MUST 清理残留房间连接与音频设备占用。

#### Scenario: 凭证失效回到身份设置
- **WHEN** 本机保存的凭证已被服务端撤销，用户点击进入频道且 `/token` 返回 HTTP 401
- **THEN** 客户端返回身份设置页，显示“本机身份已失效”类提示，本地凭证被清除，且不保留房间连接

### Requirement: 持久化身份数据并执行迁移

服务端 MUST 使用 SQLite 持久化用户与凭证数据，并在启动时执行版本化迁移。用户资料 MUST 在进程重启后保持可查询；凭证 MUST 只以哈希形式存储。数据库无法打开或迁移失败时，服务端 MUST 输出明确错误并以非零状态退出，不得继续监听端口。

#### Scenario: 重启后用户与凭证仍有效
- **WHEN** 服务端完成身份注册后重启，再使用同一凭证请求 `GET /identity/me`
- **THEN** 服务端返回 HTTP 200 与相同的 `user_id`、`nickname`

#### Scenario: 数据库初始化失败快速退出
- **WHEN** 服务端以不可写或无权限的 `DATA_DIR` 启动，或迁移脚本执行失败
- **THEN** 服务端输出明确错误并以非零状态退出，不监听绑定地址

### Requirement: 保护凭证并限制滥用

服务端 MUST NOT 在 HTTP 响应体、错误信息或日志中输出原始凭证或凭证哈希；数据库 MUST 只保存凭证哈希。服务端 MUST 对 `POST /identity/register`、`POST /domains/join` 与 `POST /token` 按来源 IP 限流，超过限制时 MUST 返回 HTTP 429 且不创建新用户、成员关系或令牌。

#### Scenario: 响应和错误不泄露凭证
- **WHEN** 客户端分别发起合法注册、非法注册和无效凭证请求
- **THEN** 所有响应体与错误信息均不包含任何原始凭证或数据库中的凭证哈希

#### Scenario: 超出限流返回 429 且无副作用
- **WHEN** 同一来源 IP 在限流窗口内对注册、加入域或令牌接口发起超过允许次数的请求
- **THEN** 超出部分的请求返回 HTTP 429，且没有产生额外用户、域成员关系或令牌
