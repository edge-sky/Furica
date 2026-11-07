# furica-shell

macOS Tauri 客户端，UI 使用无框架 HTML/CSS/JavaScript。客户端进程内持有
`Arc<furica_orchestrator::Orchestrator>`，Tauri command 直接调用 Orchestrator 公开用例，事件从
`Orchestrator::subscribe()` 转交页面；音频通过 `take_audio()` 接收既有 `PlaybackChunk`。
客户端不启动 HTTP 服务、不连接独立 Orchestrator，也不要求 HTTP 访问令牌。
独立的 `cargo run -p furica-orchestrator -- ...` HTTP 入口及其鉴权保持可用。

## 启动与打包

要求 macOS 13+、Xcode 命令行工具、Rust 1.88+、Node.js/npm。

```sh
cd furica-shell
npm ci
npm run dev
npm run build
```

构建产物位于工作区 `target/release/bundle/macos/Furica.app`。
应用默认使用 macOS Application Support 下 Tauri 为 `app.furica.desktop` 分配的数据目录。
首次启动自动初始化不带推理能力的配置，可以先使用会话管理，再在“配置”中启用能力。
默认工作区为该数据目录的 `workspace`；`system-prompt.toml` 首次复制 Orchestrator 提示词示例，
后续不覆盖，手动编辑后点击“重新加载”。

可在启动时指定已有目录或首次初始化配置：

```sh
FURICA_DATA_DIR=/absolute/path/to/data npm run dev
FURICA_DATA_DIR=/absolute/path/to/new-data FURICA_INITIAL_CONFIG=/absolute/path/to/config.json npm run dev
```

初始化配置只用于新数据库。已有数据库传入初始化文件会被 Orchestrator 拒绝。
同一数据目录不能同时由独立 Orchestrator 和客户端使用；需要切换时先退出原进程。
旧版数据库中已退役的 `limits.connect_timeout_ms`、`limits.idle_timeout_ms` 在读取时忽略，
不会改写已有配置或历史；下次完整保存时移除。供应商连接超时和 ACP 空闲超时仍独立保留。
文本供应商和云端 STT/TTS 在各自配置区直接填写 API Key，明文保存在 Orchestrator 配置中，不再读取凭证环境变量。
独立 Orchestrator 的 HTTP 访问令牌使用 `http.token`；桌面内嵌模式可留空。结构参考 `furica-orchestrator/README.md`。
HTTP 配置字段保留在 OrchestratorConfig 中，客户端不会使用它们创建监听。

## 当前交互

- 对话是主视觉区，话题历史按需展开；执行任务、ACP 记录、问题、工具与 ACP 会话收纳于“更多”。
- 底部输入区右侧提供语音切换、业务回复模型选择和发送。快捷选择仅更新 `models.overrides.reply`，可恢复跟随默认模型，不改变其他用途选择。
- 持续语音开启成功后，输入区切为聆听状态栏，窗口边缘出现流动光效；切回键盘或语音通道关闭后恢复原草稿。系统要求减少动态效果时，边缘保持静态。
- 聆听栏的“按住暂停收音”支持鼠标、触控及空格／Enter 键。按住时丢弃暂停期间新采集的音频，保留暂停前待上传的 PCM，并保持通道、心跳、播放和 Orchestrator 中尚未提交的语音段；松开、失焦或页面隐藏后恢复。暂停期间不上传静音帧，因此不会累积 VAD 停顿时间；此前已采集的音频仍可继续处理。
- 右上角进入设置，左侧目录只负责滚动到右侧连续配置区的目标位置；底部统一保存并应用。
- 本地路径使用系统选择器：工作区选择文件夹，SenseVoice 模型、词表与已启用 ACP 的程序选择文件。路径只读；取消选择保留原值，选择后点击“保存并应用”才生效。工作区和 ACP 程序路径从高级 JSON 编辑区移到独立控件，其他运行参数仍可编辑。
- 只读浏览话题历史；输入归属由 Orchestrator Router 自动判定。
- 对话、ACP 执行记录、问题、工具调用、ACP 会话分页查询，每页 50 条。
- 独立的“执行任务”页查询 Orchestrator 全局任务，包含输入归属、回复、识别、合成和描述维护；每页 50 条，不要求先选择话题。
- 查看任务公开结果或错误；对执行中的目标任务取消或提交 Steering 补充指令。终态和缓存淘汰后仍可查询持久化记录，控制结果以 Orchestrator 为准。
- 文字输入、按任务区分的实时回复预览、全局打断回复；⌘ Enter 发送，系统应用菜单支持退出。输入等待期间仍可查询和打断，继续编辑的新草稿不会被前一次发送清空。
- 持续语音开关；权限在用户开启语音时请求，不在启动时采集。
- 保存配置并应用、重新加载、查看已生效配置。配置切换允许中断当前工作。

ACP 执行记录与 Executor 调度任务分别显示。普通输入由 Orchestrator 优先 Steering 当前主任务；没有运行中的主任务时才由 Router 判断归属。任务页的补充指令只定向提交给所选任务，不改变历史话题的浏览状态，也不增加 ACP 控制协议。
本阶段使用单窗口与系统默认设备；不提供托盘、全局快捷键、系统通知、设备选择或自动恢复语音。
应用未签名或公证；分发签名由部署环境配置。

## 语音与生命周期

macOS 使用 AVAudioEngine 的 VoiceProcessingIO 启用系统 AEC，AVAudioConverter
输出 16 kHz 单声道 PCM16。VoiceProcessingIO 的采集 tap 与 mixer→output 连接在启动前
显式使用相同的单声道 Float32 客户端格式，采样率取默认输出设备的硬件采样率；播放器仍接收
16 kHz 单声道音频，由 mixer 转换。不会将系统聚合设备的多声道格式直接用作采集格式。
启动失败时，界面显示失败阶段、原始 NSError domain/code 和错误说明；系统日志中的
`Furica audio` 记录包含硬件格式、请求的客户端格式及配置后的两端格式，资源清理不会丢失错误信息。
采集缓存最多 1 秒，一批最多 1600 样本、100 ms，
一次仅一个上传在途；429 只在 Orchestrator 现有预算内重试原批次。心跳与播放独立运行。
播放缓存最多 3 秒；溢出、设备重配置、系统休眠或 Orchestrator 关闭通道时停止并释放，
重新开启创建新通道，不重放旧音频。

播放直接消费 watch 中的 generation；变化时停止并清空旧音频，入队前再次检查。
点击打断和 VAD 起声均由 Orchestrator 先清音频队列，再通知 Shell 停止此次回答的音频和文本输出；主任务继续执行。页面按输出代次冻结旧文本，Steering 生效后接受同一任务的新代次输出。
AVAudioPlayerNode 使用 `.dataPlayedBack` 回调，按条目与 content_index 累计样本数，
把实际播放完成位置交回 Orchestrator。网络接收或设备调度不作为完成依据。
代次切换前采集正在播放条目的设备位置，保留旧代次已完成反馈以修正未完整播放记录。Shell 按实际播放进度节流，超出约一秒的待播内容留在 Orchestrator 的有界队列内。
关闭窗口/退出应用时先取消语音工作并释放设备，再等待 Orchestrator 结束任务并持久化。

## 组织与对象

`src-tauri/src/application` 按历史查询、任务操作、配置、语音和生命周期拆分用例，
`src-tauri/src/platform/macos` 封装平台音频与系统文件选择器。`ui/application` 组织历史、任务和配置交互，
`ui/infrastructure` 接入 Tauri IPC 与 DOM；`ui/app.js` 协调页面与实时事件。
不新增业务领域模型或业务 DTO，复用 OrchestratorConfig、Session、TaskSnapshot、PlaybackChunk、
PlaybackPosition 和既有 Orchestrator JSON 查询契约。资源对象沿用 ShellState 与 MacAudio：

- ShellState 持有 Orchestrator、语音任务、生命周期取消信号及资源操作锁。只有语音设备、配置替换和退出共用此锁；输入、查询、打断与任务控制的并发由 Orchestrator 管理。
- MacAudio 持有 macOS 音频资源；Rust 以 RAII 入口保证退出时清理，Swift 封装系统 API。

消息与任务详情投影统一位于 Orchestrator application，HTTP 和客户端共用，页面不接收模型原始 continuation。
Native FFI 只同步复制缓冲区和既有播放位置字段，不持有 Rust 指针或将音频交给 WebView。

## 验证

```sh
cargo check -p furica-shell --offline
cargo clippy -p furica-shell --all-targets --offline -- -D warnings
cargo test -p furica-shell --offline
cargo test -p furica-orchestrator --offline --test embedded --test http --test interaction --test voice --test hot_reload --test routing --test storage
npm test --prefix furica-shell
```

麦克风授权、扬声器回声消除效果、真实模型/STT/TTS、设备切换和休眠需要在实际设备上验收。

Shell 自动验证覆盖 IPC 任务查询、公开结果投影、持久化回退、分页校验、退出拒绝接入、查询与打断不等待设备锁，以及界面定向操作、输入等待期间的交互、草稿保留和并发预览。界面测试使用 Node 内置 VM 模块和轻量 DOM 夹具，不替代 WebView 或真实设备验收。

离线打包时如 ort-sys 未定位到已安装的 ONNX Runtime，可设置 `ORT_LIB_LOCATION`
指向其 `lib` 目录；本次打包复用了本机现有静态库。

实现参考：[Tauri command](https://v2.tauri.app/develop/calling-rust/)、
[macOS Voice Processing](https://developer.apple.com/documentation/avfaudio/avaudioionode/setvoiceprocessingenabled(_:))。

正常交互无需选择话题：文本与语音输入统一交给 Orchestrator Router。侧栏只读浏览历史，不改变下一次输入的归属；手动新建、选择输入会话、改名和归档操作已移除。

## 配置校验

缺少必填项时阻止整次保存，保留当前草稿，在对应字段旁显示具体文本。后端校验错误通过 `field` 路径定位到供应商、模型、STT/TTS、VAD 或运行配置，不显示为页面顶部的通用配置错误。高级 JSON 的语法与结构问题在编辑器内提示。未启用的模块不要求补配。

## 模型设置

设置页提供供应商与模型增删表单，每个文本供应商固定名称、base_url、协议和共享 API Key，
可管理多个模型及其能力。默认模型和六种文本用途模型分别选择；添加模型不会自动激活。
添加供应商前可选择 OpenAI、Anthropic、Gemini、DeepSeek、通义千问（北京）、Moonshot、智谱或硅基流动预设，
自动填写名称、Base URL、协议和必要 API 版本；所有字段仍可修改，API Key、模型 ID 与能力参数手动填写。也可选择“自定义”。
删除被引用的模型或供应商会清除相关选择，不会自动改选其他模型。
仅保存文本模型变更时，Orchestrator 保持现有任务、语音和 ACP，新任务使用新选择。
STT/TTS 各自独立配置，本地 STT 可选择 SenseVoice；VAD 固定内置。
语音设置中的“收音与停顿”提供起声阈值、结束阈值、起声确认和停顿等待四项调节，对应 `speech.vad`；缺省沿用原值。
保存 VAD 配置后需重新开启语音；较低起声阈值放宽检测条件，也可能增加环境声触发，需用实际样本验证。
其他 Orchestrator 参数仍在折叠的 JSON 编辑器中修改。结构与运行语义见 [模型配置](../docs/model-configuration.md)。
