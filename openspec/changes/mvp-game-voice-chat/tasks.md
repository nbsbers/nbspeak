# Tasks

## 1. 环境、依赖与构建冒烟

- [x] 1.1 安装并锁定 Rust `1.99.1`（`x86_64-pc-windows-msvc`）、Visual Studio C++ Build Tools、CMake 与 `protoc`，在 `README.md` 写入前置条件与版本检查命令；验证：逐条运行文档命令，`rustc --version` 显示 `1.99.1`，`cargo --version`、`cmake --version`、`protoc --version` 均有输出，Rust 目标列表包含 `x86_64-pc-windows-msvc`。
- [x] 1.2 创建 Cargo workspace、`rust-toolchain.toml`、`.cargo/config.toml`（Windows MSVC 的 `target-feature=+crt-static`）与 `crates/nbspeak-client`、`crates/nbspeak-server` 骨架，固定 Rune revision `fbd2fa8c73c98b1a9f09ede28b907eb611edebab`（`rune` 与 `rune-kit` 同源同 revision）、`livekit = "=0.15.0"`、`livekit-api = "=0.12.3"`；验证：`cargo metadata --no-deps` 列出两个成员且无依赖解析错误，`cargo check --workspace` 通过。
- [x] 1.3 下载 GigaEdge Enhance v1.0.0 的 `gigaedge-enhance-windows-x64-onnx` 分发包，把 `quality48` 模型、所需头文件、库文件、运行时 DLL 与许可证放入 `crates/nbspeak-client/resources/gigaedge/`，并在该目录 `README.md` 记录来源 URL、SHA256、版本与实际文件布局；验证：逐个核对文件存在且校验和与记录一致，模型目录包含 `onnx/config.yaml` 与相邻 `model.onnx`。
- [x] 1.4 实现 `crates/nbspeak-client/native/gigaedge_shim.c` 与 `build.rs`：垫片按任务 1.3 确认的库形态选择匹配的 CRT 与链接方式，提供创建、处理（含 SDK 内存释放与结果拷贝）、销毁三个入口，并由 `build.rs` 把模型与 DLL 复制到可执行文件旁；验证：`cargo test -p nbspeak-client gigaedge_smoke -- --nocapture` 通过，测试用真实 `quality48` 模型初始化上下文、处理 20ms 静音输入、释放结果并销毁上下文且无崩溃。
- [x] 1.5 用最小入口同时接入 Rune `AppSpec` 窗口、LiveKit `Room` 类型、`cpal` 默认设备 API 与 GigaEdge 垫片，产出单一 `nbspeak-client.exe`；验证：`cargo build -p nbspeak-client` 链接通过，无未解析符号，`cargo run -p nbspeak-client -- --snap target/smoke.png` 生成非空 PNG，直接运行 exe 能显示窗口并正常关闭。

## 2. 令牌服务 `nbspeak-server`

- [x] 2.1 实现服务端配置加载：从 `LIVEKIT_URL`、`LIVEKIT_API_KEY`、`LIVEKIT_API_SECRET`、`BIND_ADDR` 读取并应用开发默认值，校验 `LIVEKIT_URL` 只接受带主机名的 `ws://`/`wss://`，校验 `BIND_ADDR` 为合法 `SocketAddr`；验证：`cargo test -p nbspeak-server config` 覆盖默认值、合法局域网配置、`http://` 被拒绝、非法绑定地址被拒绝。
- [x] 2.2 实现请求校验与令牌签发纯函数：裁剪首尾空白，按 Unicode 标量值校验房间名 1–32、昵称 1–24，每次生成 UUID v4 身份，签发房间限定、允许发布/订阅音频、禁止发布数据、显示名为昵称、有效期 12 小时的 JWT；验证：`cargo test -p nbspeak-server token` 覆盖空值、超长、首尾空白、两项权限、`can_publish_data` 为假、12 小时过期时间差、相同输入连续两次身份不同，并用 HS256 验签解码令牌。
- [x] 2.3 实现 `POST /token` 路由与服务启动：合法请求返回 200 与 `{url, token}`，非法 JSON、缺少字段、校验失败返回 400 与 `{error}`，绑定失败或非法配置以非零状态退出；确保响应体、错误信息与启动/退出日志均不含 API secret 原值，且不记录请求体；验证：`cargo test -p nbspeak-server http` 覆盖 200、400、非法 JSON、非法 `LIVEKIT_URL`、端口被占用，并断言所有响应与捕获日志都不包含配置的 secret。
- [x] 2.4 在 `README.md` 记录 `nbspeak-server` 的环境变量、默认值、启动命令、`curl` 成功与失败示例，以及“无鉴权、仅限可信局域网、默认只监听回环地址”的安全说明；验证：在干净 shell 中按文档零配置启动服务，文档中的两条 `curl` 命令分别返回 200 与 400，响应体与文档描述一致，`LIVEKIT_API_SECRET` 不出现在输出中。

## 3. 客户端房间会话核心

- [x] 3.1 在客户端实现令牌 HTTP 客户端：向 `<token_base>/token` 发送裁剪后的 `{room, nickname}`，请求与连接超时各 5 秒，区分网络不可达、非 2xx、响应缺少或为空 `url`/`token` 三类错误；验证：`cargo test -p nbspeak-client token_client` 用本地测试 HTTP 服务覆盖成功、400、非法 JSON、缺少字段与超时，断言错误信息可读且不泄露 token。
- [x] 3.2 实现 `RoomSnapshot` 与纯函数形式的事件归并（成员加入/离开/改名、静音/取消静音、活跃说话人集合变化、重连/重连成功/断开、本机静音变化）：列表包含本机“我”与远端成员、每次重建都与最新事件一致；验证：`cargo test -p nbspeak-client snapshot` 覆盖规格中成员加入、离开、改名、远端静音、说话高亮、停止说话与离开取消高亮、重连后列表刷新等场景。
- [x] 3.3 实现 `SessionHandle` 与会话线程：独立线程内运行 Tokio runtime，依次执行令牌获取与 `Room::connect`，通过 `AppHandle::update` 推送 `Entered`/`Snapshot`/`Ended`，支持 `Leave` 与 `SetMuted` 命令，并保证加入失败时停留在加入页语义所需的原因与资源释放；验证：`cargo test -p nbspeak-client session` 覆盖令牌失败与连接失败返回错误，并用本地 `livekit-server --dev` 与 `nbspeak-server` 启动两个会话，确认双方快照能看到对方、改名同步、离开后对方列表移除本机且会话线程在超时内退出。
- [x] 3.4 实现重连与最终断开处理：`Reconnecting` 保留界面并标记“重连中”，`Reconnected` 重建最新快照与播放源对账，`Disconnected` 或重连失败结束会话、触发资源停止并发送带原因的 `Ended`；验证：`cargo test -p nbspeak-client reconnect` 用事件序列测试状态与快照，集成测试停止并恢复本地 `livekit-server` 分别观察自动恢复与失败回到加入页两种结果，且失败路径不残留 Tokio 任务。
- [x] 3.5 在 `README.md` 记录本地开发栈启动顺序（`livekit-server --dev`、`nbspeak-server`、POC 客户端入口）与默认端口；验证：按文档从全新终端依次启动无报错，`livekit-server` 使用 `7880/7881/50000-60000`，`nbspeak-server` 监听 `127.0.0.1:8787`，文档命令与后续 UI 入口一致。

## 4. 麦克风采集、GigaEdge 降噪与门限发布

- [x] 4.1 实现 `audio/resample.rs` 流式单声道重采样器与帧重排工具：支持 44.1 kHz 与 48 kHz 双向转换、跨调用保留相位、按 960 采样切帧、启动不足一帧补零、一次超出 960 采样时保留余数、停止时丢弃不足一帧的尾部；验证：`cargo test -p nbspeak-client resample` 覆盖 44.1k→48k 连续输出长度、48k→44.1k、启动 3 帧全零、1440 采样拆成 960+480 拼接、任意分块输入结果与一次性输入一致、停止后余数被丢弃。
- [x] 4.2 实现门限状态机纯逻辑：对 48 kHz 单声道帧计算 RMS dBFS（全零为 -120），电平大于等于门限立即放行并重置保持计数，低于门限时执行 15 个后续帧的 300ms 放行保持，保持期间达标重新计时，超过后输出全零帧，静音时重置为关闭；验证：`cargo test -p nbspeak-client gate` 覆盖恰好等于门限、-35 dBFS 对 -40 dBFS 放行且采样不变、280ms 不截断、第 15 个后续帧仍放行、第 16 个后续帧变全零、保持期第 10 帧重新达标后重新计 300ms、静音与取消静音行为。
- [x] 4.3 实现 `gigaedge` 安全包装：初始化 `quality48`（同线程创建/使用/销毁），输出缓冲重组与 80ms FIFO 上限，初始化或处理失败时切换为原始麦克风直通、丢弃旧降噪输出 FIFO、重置门限保持并只通知一次“降噪不可用”；验证：`cargo test -p nbspeak-client gigaedge_pipeline` 覆盖真实模型启动（前若干拍输出静音帧且后续连续 960 采样）、处理错误注入后当拍与后续拍为输入直通、门限状态重置、警告只发送一次；并确认 `README.md` 已记录资源位置、降级行为与耳机要求。
- [x] 4.4 实现采集回调与采集处理线程：cpal 默认输入设备默认配置共享模式，回调归一化为单声道 f32 后经容量 8 的有界同步通道 `try_send`，满则丢弃并计数；处理线程按 `Instant` 20ms 节拍取 960 输入采样，输入积压超 200ms 丢弃最旧，超时接收保证停止信号 20ms 内响应；静音时继续处理但丢弃输出帧并重置门限，取消静音后下一拍立即恢复判定；验证：`cargo test -p nbspeak-client mic_worker` 通过注入合成块与假时钟验证连续 5 拍均为 960 采样、通道满丢弃不阻塞、200ms 积压被裁剪、静音期间不产生任何待发送帧、停止调用 20ms 内返回并成功 join 线程；另在带默认麦克风的机器上运行冒烟测试确认采集流成功启动和无回调崩溃。
- [x] 4.5 把麦克风链路接入会话：创建 `NativeAudioSource`（关闭 SDK 自带 AEC/NS/AGC，48 kHz 单声道，200ms 缓冲）、发布 `microphone` 轨道，容量 10 帧的异步队列满时丢帧，静音同时调用 `mute()`/`unmute()` 与原子量，采集或发布失败转为房间页警告且不离开房间，离开/断开时按“停采集→停线程并销毁上下文→断开房间”释放；验证：`cargo test -p nbspeak-client mic_session` 用桩发送端验证 20ms 帧进入 `capture_frame`、队列满不阻塞处理线程、静音后无帧且调用 `mute()`、取消静音恢复门限、发布失败只产生警告；并用本地 `livekit-server --dev` 集成测试确认第二个会话能订阅到该轨道且离开后轨道消失。

## 5. 远端混音与播放

- [x] 5.1 实现混音核心：每个轨道一个容量 9600 采样（200ms）的 `VecDeque<f32>`，写入超限时从队首丢弃多余采样，混合时每路弹出 1 个采样（空则贡献 0）求和并 `clamp(-1.0, 1.0)`；支持按轨道 SID 添加、移除与清空；验证：`cargo test -p nbspeak-client mixer` 覆盖两路同时相加、单路溢出只影响自身且长度保持 9600、单路耗尽输出其他路且不重复旧采样、耗尽后新数据继续播放、和超过 1.0 时削波且不回绕、移除某路后其数据不再参与混合。
- [x] 5.2 实现默认输出设备播放适配：按默认输出设备的默认配置打开 cpal 输出流，在回调中从混音器取 48 kHz 单声道采样、用跨回调保留相位的线性插值转换到设备采样率、复制到全部声道并写入，输出设备打开失败或回调报错转为警告且不终止会话，离开时先暂停并 Drop 流再清空混音器；验证：`cargo test -p nbspeak-client playback` 离线测试 48k→44.1k 输出长度与连续相位、单声道到双声道复制、静音填充与跨回调无缝；并在带默认输出设备的机器上运行冒烟测试确认输出流启动、停止后设备可被其他程序打开；同时在 `README.md` 补充默认输出设备与耳机要求。
- [x] 5.3 把远端播放接入会话：`TrackSubscribed` 时用 `NativeAudioStream::new(rtc_track, 48000, 1)` 创建流并启动读取任务、按 SID 去重加入混音器，`TrackUnsubscribed` 与远端成员离开时中止任务并移除源，加入与 `Reconnected` 后根据房间已订阅轨道补建/对账，轨道订阅失败只记警告；验证：`cargo test -p nbspeak-client playback_session` 覆盖重复订阅不产生双份音频、退订与离开后源被移除且任务结束、重连对账不重复、订阅失败产生警告；并用本地 `livekit-server --dev` 集成测试让会话 A 发布合成音频、会话 B 的混音器缓冲收到对应采样，A 离开后 B 的源数量归零。

## 6. Rune 界面与会话接线

- [x] 6.1 实现加入页：token 服务地址默认 `http://127.0.0.1:8787`，含房间名与昵称输入、加入按钮、字段错误与加入中状态；实现与规格一致的本地校验（合法 `http://`/`https://`、裁剪后房间 1–32 与昵称 1–24），非法输入不发请求，加入中禁用按钮；验证：`cargo test -p nbspeak-client ui_join` 覆盖默认值、空白输入、非法 URL、超长输入、首尾空白裁剪、加入中禁用；并用无头截图与元素树确认默认态、字段错误态、加入中态可见且对应元素存在（`--snap` 与 `--tree` 输出非空）。
- [x] 6.2 实现房间页：显示房间名、连接状态、带“我”标识与静音标记的成员列表、说话高亮、本机实时电平表、`-60..-20 dBFS`、步长 1、默认 `-40` 的门限滑块、静音控件、离开按钮与各类警告（降噪不可用、麦克风不可用、输出设备不可用、重连中）；验证：`cargo test -p nbspeak-client ui_room` 覆盖成员增删、静音标记、说话高亮、滑块范围与步长、警告显示与重连状态；并用 Rune `--script` 与 `--snap` 对初始房间、有人说话、本机静音、降噪警告、重连中五种状态各生成截图与元素树并断言关键文案和控件存在。
- [x] 6.3 把 UI 接入 `SessionHandle`：提交加入时启动会话并切到加入中，收到 `Entered`/`Snapshot` 进入或刷新房间页，滑块直接更新门限原子量，静音控件立即写原子量并发送命令，电平以不超过 20Hz 的节拍合并推送，收到 `Ended` 返回加入页并清空房间视图和错误/原因提示，失败后可再次加入；验证：`cargo test -p nbspeak-client ui_flow` 用可控事件源覆盖加入成功、令牌失败、连接失败、离开、最终断开与重新加入；并按 `README.md` 启动本地开发栈手动走完一次加入→静音→离开→重新加入流程，界面全程可响应。
- [x] 6.4 实现关闭窗口时的延迟关闭：存在活动会话时 `on_close_request` 返回 `CloseResponse::Defer`，发送关闭信号并等待 `Ended`（最多 2 秒），完成后再次关闭窗口；无会话时直接关闭；防止清理期间重复触发加入或离开；验证：`cargo test -p nbspeak-client close_flow` 覆盖无会话直接关闭、有会话延迟关闭、清理完成关闭、2 秒超时兜底；手动在房间内播放远端声音并说话时关闭窗口，确认进程在 2 秒内退出、服务端成员列表移除本机、重新启动客户端可再次打开麦克风与扬声器。

## 7. 端到端验证、打包与文档收尾

- [ ] 7.1 双客户端本机端到端验收：按 `README.md` 启动 `livekit-server --dev`、`nbspeak-server` 与两个客户端，用不同昵称加入同一房间；验证：互相能听到经过门限放行的语音，低于门限时队友听不到、持续说话 300ms 保持内不截断词尾、静音后队友看到静音标记且完全听不到、说话时本机与队友列表均出现说话高亮、成员加入与离开实时反映、离开后重新加入成功；把验收步骤与结果对应的检查项补全到 `README.md`。
- [ ] 7.2 局域网与降级路径验收：在第二台机器把客户端 token 服务地址指向 `http://<主机局域网 IP>:8787` 加入同一房间；验证：双向语音可通，防火墙放行 `7880/7881/8787` 与 `50000-60000/UDP` 后正常，未放行时错误提示可读且可重试；另分别临时改名 `quality48` 模型目录、禁用默认输出设备、占用 token 服务端口验证“降噪不可用仍可通话”“输出不可用仍可发送并显示错误”“token 不可达停留加入页可重试”，并在 `README.md` 记录排查步骤。
- [ ] 7.3 打包与运行目录验证：用 `rune bundle` 生成 Windows 发布包并确保 GigaEdge 运行时 DLL、`quality48` 模型配置与模型文件、许可证随包放在可执行文件旁，补齐 `README.md` 的构建、打包、启动、已知限制（无 AEC、无账号、仅可信局域网）说明；验证：把发布目录复制到任意其他路径并从不同当前工作目录启动，客户端能连接、无“降噪不可用”警告、音频可通，发布包内不含 `LIVEKIT_API_SECRET` 或任何服务端密钥。
- [ ] 7.4 全量回归：运行 `cargo test --workspace`、`cargo build --workspace --release`、Rune `check` 与全部无头 `--snap`/`--script` 检查、`openspec validate mvp-game-voice-chat --strict`；验证：全部命令成功且无失败或遗留未解决的警告；复核 `README.md` 中每条命令可照抄执行，清理测试产生的临时截图、日志与本地数据文件。

## Workflow follow-up

- 在用户确认实现与验收完成后，再归档 `mvp-game-voice-chat` 并验证归档后的 spec。
