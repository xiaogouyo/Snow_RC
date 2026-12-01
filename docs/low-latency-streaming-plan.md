# SnowRC 低延迟与真实帧率方案

基线为 v0.0.38。第一阶段针对已建立的 Windows 桌面会话，验证 1080p120；第二阶段覆盖 2560×1600、摄像头、同时开两路和本地录像。下文的性能数值分为其他项目的公开实测、按带宽计算的上限、SnowRC 拟议验收目标。SnowRC 的双机实测结果仍待取得。

## 其他项目怎么做

| 案例 | 可核对的做法 | SnowRC 可以采用的部分 |
| --- | --- | --- |
| Sunshine / Moonlight（开源） | Sunshine 在 Windows 支持 DXGI Desktop Duplication，支持 NVIDIA、Intel、AMD 硬编码；Moonlight 分开统计网络、解码和显示排队。在 Android 客户端，最低延迟档解码后尽快呈现，均衡档最多额外缓存一帧。 | 把采集和编解码移入 GPU，给交互模式设置明确的播放等待上限，实测不同显示设备的表现。[Sunshine 配置](https://docs.lizardbyte.dev/projects/sunshine/v2026.213.34323/md_docs_2configuration.html) · [Moonlight 统计和播放策略](https://github.com/moonlight-stream/moonlight-docs/wiki/Frequently-Asked-Questions) |
| Parsec（商业软件，有公开工程实测） | UDP 传输把拥塞反馈给编码器。官方在千兆局域网、240 Hz 显示器、1000 FPS 相机的实验中，从输入到画面变化测得远控 23 ms、本机 16 ms，额外开销为 7 ms。 | 借鉴同机基线和外部测量方法，将实际延迟与编码器、网络和显示的统计对应起来。[协议设计](https://parsec.app/blog/a-networking-protocol-built-for-the-lowest-latency-interactive-game-streaming-1fd5a03a6007) · [实验方法与原始结果](https://parsec.app/blog/testing-game-streaming-input-latency-on-parsec-with-diy-instructions-49ae838f45a7) |
| RustDesk（开源） | 视频质量控制在适用编码模式下先回调码率并保留帧率下限，根据连续反馈确认拥塞，恢复时逐步上调。 | 编码器超时、上行拥塞和低运动量使用不同处理方式。静止桌面帧数少可以是正常现象。[RustDesk 视频质量控制源码](https://github.com/rustdesk/rustdesk/blob/master/src/server/video_qos.rs) |

## v0.0.38 的限制在哪里

- 桌面主路径使用 GDI 拉伸、转换像素、CPU 逐帧编码 JPEG。控制端解码到内存，再更新 egui 纹理。增加分辨率会同时增加像素复制量、编解码工作量及所需带宽。[Windows 采集](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/snowrc_windows.rs#L141) · [控制端纹理更新](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/remote.rs#L627)
- 摄像头优先选最高原生分辨率，并在该分辨率内选择帧率；现有发送路径会编码质量 100 的 JPEG。默认总上传预算 8 Mbps，即使全给一路 120 FPS，平均每帧也只有约 8.3 KB。举例，一帧若有 100 KiB，120 帧/秒仅图像数据就要 98.3 Mbps。实际每帧大小需在测试机记录。[摄像头编码](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/camera.rs#L64) · [默认策略](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/network.rs#L30)
- 视频使用默认可靠、有序的 WebRTC 数据通道分片传输，同时设有应用层帧确认窗口。目标 120 FPS 时允许最多 30 个尚未确认的帧。它不代表必然产生 250 ms 的延迟，但丢包重传或积压时，旧数据可能推迟新画面。v0.0.38 的解码器已优先处理最新待解 JPEG；这有助于接收端赶上进度，发送端已排队的数据仍占链路。[桌面数据通道](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/remote.rs#L1055) · [发送窗口](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/network.rs#L66) · [最新帧解码](https://github.com/xiaogouyo/Snow_RC/blob/v0.0.38/src/bin/snowrc/remote.rs#L991)

历史截图中同时出现过「接收 35.1 FPS，显示 118.2 FPS」和大量重复帧。另一次会话则显示「实收 2560×1600，协商目标 1 FPS」。前者需要分开记录新画面与重复呈现，后者要沿协商、采集、编码和带宽预算找出限速点。截图没有记录实际 RTT、逐帧大小或源端持续更新速度，不能据此锁定单一原因。

## 实施顺序

1. **先给同一帧编号。** 给源画面、编码输出、接收、解码、呈现和录像保留同一个帧 ID 或能相互映射的媒体时间戳。区分源更新 FPS、唯一呈现 FPS、重复呈现、丢弃、最长停顿和实际分辨率。控制端同时显示选中的 ICE 路径、传输协议、RTT、实际码率。按区间取 WebRTC 累计计数的差值，分别算解码和抖动缓冲时间。端内耗时用单调时钟；未经校准的跨机器时间戳不能直接相减。[W3C WebRTC 统计定义](https://www.w3.org/TR/webrtc-stats/)
2. **先做单路桌面的 Windows GPU 路径。** 在正常交互桌面使用 DXGI Desktop Duplication 取得 D3D11 纹理，在 GPU 完成缩放、色彩转换，再交给支持该模式的 Media Foundation H.264 硬件编码器。控制端硬解后直接呈现视频纹理，egui 继续绘制工具栏。首版只新增 H.264，优先使用系统组件，保留旧端兼容。启动时验证两端在指定分辨率、帧率、profile/level 下能持续工作，包括 GPU 适配器不一致的机型。低延迟档关闭前瞻和 B 帧重排，支持时使用约一帧的码率缓冲。以协商结果和实测耗时确认硬件路径。[微软桌面采集](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) · [微软 D3D11 硬解接口](https://learn.microsoft.com/en-us/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation) · [NVIDIA 编码指南](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/index.html)
3. **迁移视频传输。** 在原有会话的能力协商中增加 H.264 WebRTC 视频轨，两端都支持时走 RTP/SRTP。账号授权、ICE、TURN 和可靠控制通道继续复用。发送端依据丢包、排队时长和可用吞吐驱动编码器调码率；接收端通过 RTCP 请求恢复关键帧，重传要赶得上播放截止时间。实现时验证锁定版本库的反馈与节奏控制，单纯添加视频轨不足以完成拥塞控制。编码前可以替换过时原始帧；编码后须尊重参考帧依赖，丢失依赖时请求 IDR。播放器只尝试显示最新可呈现的完整画面。旧客户端继续协商 JPEG。[webrtc-rs 媒体示例](https://github.com/webrtc-rs/webrtc/blob/master/examples/README.md)
4. **再做双路调度。** 桌面与摄像头共享一份实测上行预算，输入和控制消息优先。按用户偏好默认桌面优先，焦点切换后把额外预算给前台。先预留两路各 30 FPS 所需开销，前台再尝试 60、90、120。码率不足先适度调整压缩，自动画质档再降分辨率；固定分辨率或摄像头原画档保留像素尺寸，必要时下调实际 FPS 并显示原因。摄像头按选定分辨率实际支持的帧率封顶，例如最高画质是 4K30，前台目标就是原生 30 FPS。切焦点时避免频繁重建会话，窗口稳定后再逐级恢复画质。
5. **让本地 MP4 与看到的画面对齐。** 从呈现环节取已显示帧的 ID 和时间戳，以独立录像队列写盘。复用压缩码流前，先验证丢帧后参考帧链、时间戳和录像内容仍与呈现一致；无法对应时，用已呈现纹理异步硬编码。分别统计录像写入、显示重复和真实新帧。测试录像开关、分辨率切换、慢磁盘和摄像头音画同步，任何写盘阻塞都应有明确状态。

## 验收条件

以下为建议的工程门槛。每项同时记录源刷新率、两端显示刷新率、GPU、实际编码器、链路类型及码率，以便复现。

| 场景 | 实验条件 | 建议通过条件 |
| --- | --- | --- |
| 单路有线桌面 | 同交换机、两端 120 Hz 或以上、源持续生成带编号的新帧、1080p120，持续 10 分钟 | 唯一呈现帧数至少为源目标的 99%（120 档平均 ≥118.8 FPS），呈现间隔 P99 ≤16.7 ms；记录最长冻结及丢帧原因。只在全部目标帧都实际呈现时标记为零丢帧 |
| 输入延迟 | 同一应用、显示器与输入设备交替做本机及远控测试，各至少 200 次，用按键联动 LED 和 ≥1000 FPS 相机或光电传感器测屏幕固定位置 | 建议目标为有线局域网远控额外延迟中位数 <10 ms；同时公布本机和远控点击到出画的 P50/P95。普通 120 Hz 设备首先争取远控总延迟 P95 ≤35 ms。总延迟也要低于 10 ms 时，单列高刷硬件专项，以外测 P95 <10 ms 判定 |
| 公网与中继 | 分开测试 UDP 直连与 TURN；分别注入 20、40、80 ms RTT，0%、1%、3% 丢包，加入抖动及带宽骤降 | 对 RTT ≤40 ms、稳定且带宽足够的直连场景，先争取远控总延迟 P95 <80 ms。受限链路报告实际新帧、最长停顿与降档原因，观察拥塞解除后的恢复时间 |
| 双路与录像 | 同时播放持续变化的桌面和摄像头，轮流将两者置前，分别开关 MP4 录像；覆盖 1080p 与 2560×1600 | 对两路均支持 30 FPS 且带宽充足的设备，各自唯一呈现 ≥29.7 FPS；具备 120 FPS 能力的前台流单独验收 118.8 FPS。录像核对同一时段的帧 ID、顺序、时长及实际分辨率 |

第一轮用同一对电脑、相同实际分辨率/刷新率/码率、同一段滚动文字和动态画面，对比现有 SnowRC、Sunshine/Moonlight 和新路径。单机采集编码先过关，再做局域网，最后测试真实公网和中继。若局域网已慢，优先查采集、硬编、硬解及呈现；若仅公网变慢，检查候选路径、上行拥塞和排队。最终按实测条件标注产品可达到的指标。

## 复现本机媒体测试

从仓库根目录打开 Visual Studio x64 Native Tools 命令提示符，执行以下命令。测试使用两个线程、20 Mbps 编码目标和带帧号的合成色块。它检查编码输出、解码时间戳、GPU 纹理的颜色与方向，并统计新帧和相邻新帧间隔。时间测至 OpenGL 完成，显示器扫描输出和网络耗时需在双机测试中另行测量。

```bat
if not exist target mkdir target
cl /nologo /EHsc /std:c++17 /O2 /Fetarget\bench-video.exe /Fotarget\bench-video.obj tests\windows\bench-video.cpp d3d11.lib dxgi.lib mfplat.lib mfuuid.lib ole32.lib oleaut32.lib wmcodecdspuuid.lib opengl32.lib gdi32.lib user32.lib winmm.lib
target\bench-video.exe 1920 1080 72000
```
