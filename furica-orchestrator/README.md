# furica-orchestrator

Furica 桌面应用的内嵌业务编排层。组织上下文并通过 Executor 调度推理、识别和语音合成任务，
由外壳负责音频设备、权限、AEC、重采样和播放。源码仅依赖既有模块的公开接口。

正常交互使用 `Orchestrator::input` 与 `Orchestrator::open_voice_input`，由 Orchestrator Router 判别内部 Session，
组装上下文后提交 Executor 任务。音频识别、推理与流式语音合成均可独立调度；任务查询、取消、
Steering 与持久化记录见 [Orchestrator / Executor 任务边界](../docs/orchestrator-executor-task-refactor.md)。
Session 由 Router 内部创建与选择；客户端只提交输入，不指定或切换 Session。

Orchestrator 维护唯一主任务：运行中新输入直接 Steering；否则经过 Router 归属判断后新建并更新标志。
`health()` 的 `primary_task_id` 暴露当前运行任务。主任务可通过 `create_subtask(prompt)` 派发后台任务，
完成事件保存后由 Router 判断忽略、Steering 或回复；需要响应时复用当前主任务，或在其已结束时新建。
子任务使用 reply 的模型选择，事件判断使用 route，子任务不直接向用户输出或递归派发。

`interrupt()` 与 VAD 起声只打断当前回答的文本和音频输出，保留主任务执行。
音频队列由 Orchestrator 持有并先清空，再通知 Shell 清设备缓冲、丢弃旧代次输出。
语音任务以 `SpeechInterrupted` 结束合成和播放等待；未完整播放的整段原文及实际进度
保存到现有 Message/ExecutionContext，并用于下一轮或 Steering 上下文。旧代次反馈仅修正其原语音记录。

模块名统一使用 `furica-orchestrator` / `furica-executor`；编排层入口为 `Orchestrator`，
配置为 `OrchestratorConfig`，Shell 通过 `orchestrator_call` 调用并监听 `orchestrator-event`。
数据库表 `host_configuration` 与数据目录锁文件 `.host.lock.sqlite3` 保留既有名称，
以继续读取现有配置并维持同一数据目录的互斥保护；它们不表示模块职责。

## 启动

`models` 可以省略，默认没有供应商或激活模型；`acp`、`speech.stt`、`speech.tts` 可省略或设为 `null`。
文本供应商、默认模型与用途覆盖的完整结构见 [模型配置](../docs/model-configuration.md)。VAD 使用内置 Silero，无需配置路径。
不启用任何推理能力时，可使用 `config.minimal.example.json`，只配置工作区；
Orchestrator 仍提供健康检查、配置和历史记录查询，文字输入返回 `model_unavailable`，语音入口返回 `voice_unavailable`。
配置检查集中在 Orchestrator，只检查已启用能力需要的参数；Executor 接收上层准备好的运行参数并向外报告执行错误。

需要文字对话时，填写 `config.example.json` 中的供应商名称、`base_url`、API 协议、API Key 和模型列表，并单独选择默认模型；
需要 ACP 时再填写 Agent 启动配置。示例中的 `.example` 域名和路径是占位值。
STT 与 TTS 可分别配置：连续语音输入需要 STT 和激活的文本模型，分段使用内置 VAD，TTS 用于可选的 `speak` 输出。
只有配置会话模型时才需要 `<data-directory>/system-prompt.toml` 和模型凭证；
不配置模型时不会读取提示词文件。所选模型必须支持已有的工具调用契约。
Shell 使用 [桌面启动方式](../furica-shell/README.md)。
Rust 调用方使用 `bootstrap::start_embedded(data_dir, initial)` 获得 `Arc<Orchestrator>`。
`initial` 只在首次初始化时传入 JSON 文件路径，后续启动从 SQLite 读取配置。
旧版初始化 JSON 需移除顶层 `http` 字段。供应商和云端 STT/TTS 的 `api_key` 直接填写并保存，不读取环境变量。
Orchestrator 为数据目录设置 Unix 0700 权限。
`configuration.sqlite3` 同时保存配置与会话记录，不能作为网站静态目录公开。
进程通过 `.host.lock.sqlite3` 的排他锁独占数据目录，第二个进程在访问数据库前被拒绝，进程退出自动释放。
内嵌调用方退出时调用 `shutdown()`，停止接入并释放语音，等待 Executor 和 ACP 清理，再提交剩余消息。

## 配置更新

`saved_configuration()` 查询 SQLite 中保存的配置，`config()` 查询最近一次成功发布的配置。
`update_configuration()` 若仅变更 `models`，校验并构建所选模型后事务保存、发布新配置；
现有任务持有原模型继续执行，语音与 ACP 不重建，后续任务使用用途覆盖或默认模型。
其他配置更新与显式 reload 先构建候选实例，再中断旧推理、语音和 ACP 任务、保存最终状态，
事务保存配置并切换整套实例。
`reload_configuration()` 读取已保存的配置并走相同应用流程。修改 SQL 或提示词文件后需显式调用重载。

整套能力重建期间拒绝新的业务操作，`health()` 返回 `ready:false, updating:true`。
整套重建完成后业务记录保留，已中断任务不自动恢复或重放，语音通道需要重新打开。
配置、提示词、凭证或实例构建失败不影响旧任务。停止旧任务后发生清理或持久化失败时，
Orchestrator 保持未就绪，不发布候选实例；排除故障后再次保存或重载可重建运行状态。
更新由 Orchestrator 持有的工作任务完成，调用方取消等待后，已经开始的切换仍会完成。
配置使用 SQLite 结构化表，SQL 列直接映射现有 `OrchestratorConfig`，正常读写不经过 JSON：

| 表 | 内容 |
| --- | --- |
| `host_configuration` | 单行工作区和运行限制，数值使用 INTEGER |
| `configuration_providers` / `configuration_models` | 供应商与模型，分别保留列表顺序；模型能力使用 0/1 INTEGER |
| `configuration_model_selections` | 默认模型（`purpose='default'`）及用途覆盖，外键引用供应商下的模型 |
| `configuration_speech` / `configuration_stt` / `configuration_tts` | 可选语音配置、REAL 类型的 VAD 阈值及对应供应商字段 |
| `configuration_acp` / `configuration_acp_args` | 可选 ACP 配置及按 `position` 排序的启动参数 |

配置表使用 STRICT 类型约束；默认值与现有配置类型一致，省略可选模块时不保存对应行。
读取在同一事务快照中组装并校验配置，不改写数据库；整份保存采用事务替换，切换协议或关闭模块不会遗留旧字段。
数据库版本为 6。首次打开版本 4 时，将键值配置事务迁移为结构化表。打开版本 5 时，事务移除监听和令牌列以及 Origin 表。
迁移保留会话与任务表，失败时回滚表结构、数据和版本。
版本 4 仍只接受当前模型目录与明文凭证结构，不兼容更早的单模型或环境变量引用配置；其他数据库版本拒绝打开。
直接修改数据库只改变保存配置，不会立即更新运行实例；显式 reload 才应用。
模型、STT/TTS、ACP、提示词以及相关运行限制支持整体重建。
修改 `workspace`、`limits.channel_capacity` 或 `limits.context_max_bytes` 时，整次更新被拒绝，返回 `restart_required` 和具体字段。
显式 reload 遇到这些变化也会拒绝应用，但不撤销外部已经写入的 SQL。
凭证直接从本次配置读取；供应商配置使用 `api_key`。
更换模型后保留历史的通用消息。协议专属 continuation 由供应商 ID、协议、地址、模型与协议设置自动标识来源；来源不兼容时，Orchestrator 为新任务移除旧 continuation 及依赖它的推理摘要。
启动时校验配置、加载选中能力和本地文件；云端连接/账号是否有效仍需真实调用验证。

配置校验错误携带 `field` 路径和具体的 `message`。设置页在对应字段或模块内显示文本，缺少必填项时阻止整次保存并保留草稿；未添加的供应商、未启用的 STT/TTS 或 ACP 不要求补配。

## 系统提示词

数据目录中的 `system-prompt.toml` 是系统提示词的唯一来源，只包含一个字符串 K-V：

```toml
system = '''
你是 Furica。默认使用 {{language}}，解释时间时采用 {{timezone}} 时区。
当前工作目录为 {{workspace}}。
'''
```

文件中的多行文本可直接手动编辑，示例还包含系统描述、功能调用策略与结果解释规则。
配置会话模型时，文件在启动和每次保存或重载配置 时读取，即使配置相同也重新读取；文件必须存在、使用 UTF-8、大小不超过 1 MiB。
格式错误、额外键、非字符串值、空白提示词、未知或未闭合变量会阻止启动。
渲染后的文本仍受 `limits.max_context_bytes` 约束，模型请求还会统一计算历史和工具定义的预算。

运行时变量值与一次替换逻辑位于 `src/prompts/application.rs`，通过 `prompts::render_system` 构造系统提示词：
`language` 默认“简体中文”，`timezone` 默认 `Asia/Shanghai`，`workspace` 来自现有 OrchestratorConfig。
增加变量或调整默认语言/时区时只需修改 `runtime_variables`；变量值中的模板标记不会再次展开。
这里的时区提示只影响模型解释时间的约定，不实现时钟或定时任务。
executor 继续接收渲染后的字符串，不读取 TOML 文件。工具参数和可用性仍以本次请求的实际工具定义为准。

`OrchestratorConfig.instructions` 已移除，新的初始化 JSON 与配置 API 不再接受该字段。
读取现有版本 4 数据库时，会忽略遗留的 `instructions` 配置项，下次保存完整配置时将其移除；
旧提示词如需继续使用，请手动迁入 TOML。系统提示词不再作为 orchestrator 配置写入数据库，
模型执行时使用 Orchestrator 为本次任务组装的 instructions。

## 提示词构造

`prompts` 是 Orchestrator 上下文组织阶段使用的独立模块，接收模板和调用方准备的变量，返回提示词字符串。
`PromptStrategy::build(variables, max_bytes) -> Result<String>` 定义构造接口；内置 `TemplateStrategy<'a>` 只持有模板引用。
上下文组织根据入口和用途选择策略，可通过 `&dyn PromptStrategy` 调用，也可实现该接口提供其他拼装规则。
`prompts::render_template(template, variables, max_bytes)` 支持 `{{name}}` 占位符；变量以
`&[(&str, &str)]` 传入，允许多行内容，只替换一次。未知或未闭合变量、空白结果和超过字节上限的结果返回错误。

```rust
use furica_orchestrator::prompts::{PromptStrategy, TemplateStrategy};

let strategy = TemplateStrategy::new("补充上下文：{{context}}");
let prompt = strategy.build(&[("context", "调用方准备的信息")], 4096)?;
```

Router 的路由、总结、澄清、描述维护判断和描述生成统一通过 `prompts::render_router` 选择模板并构造提示词。
数据目录可提供 `router-prompts.toml`，使用 `route`、`summary`、`clarify`、`description_judgment`、`description`、`event` 字符串键覆盖对应模板；
文件或键缺失时使用内置模板，文件损坏或值不合法时返回错误。每次上下文组织重新读取，编辑后无需重载配置。
Router 模板支持与系统模板相同的 `language`、`timezone`、`workspace` 变量，文件上限 1 MiB，构造结果受 `limits.max_context_bytes` 约束。

模板读取由 `infrastructure/prompts.rs` 负责；提示词构造本身不读取文件、不查询会话或调用模型。
用户输入、候选会话、历史和工具结果继续作为消息数据交给 Executor。子任务事件通过 ExecutionContext 传入；event 判断返回 `{"action":"ignore"}`，或带 `instruction` 的 `steer` / `reply`，不将事件伪装为用户输入。

## 内嵌调用

Shell 使用 `input(text)`、`open_voice_input(owner)` 和任务控制接口，通过 `subscribe()` 接收事件。
文本输入优先 Steering 运行中的主任务；没有主任务时经 Router 判断归属。
历史查询不改变下一次输入的归属。

语音流由 Orchestrator 接收和分段，每段通过 Executor STT 任务识别；识别结果经保守清理后进入同一个输入流程。
`voice/domain.rs` 清理有明确分隔的“呃、额、嗯”等犹豫声，清理后为空或仅标点则不路由、不创建业务会话。
独立确认“嗯”、短指令“好／不／停”、有歧义的“那个／就是／然后”和引号内原文保留。
此规则只作用于语音识别入口，任务记录保留原始转写，键盘输入不改写；没有凭空屏蔽“谢谢观看”等可能真实说出的句子。
语音采集、识别、推理和播放独立运行。只有活动语音通道且具备 TTS 时才向业务任务提供 speak 工具。

`speech.vad` 可省略；四项可分别设置，未填字段使用默认值：

```json
{"speech_threshold":0.5,"silence_threshold":0.35,"min_speech_ms":64,"min_silence_ms":300}
```

阈值须满足 `0 < silence_threshold < speech_threshold < 1`；起声确认支持 1–1000 ms，停顿等待支持 1–5000 ms，
均按 32 ms 完整帧向上取整。降低起声阈值会放宽触发条件，延长起声确认会要求更长的连续候选音频；
这些可调参数需要结合真实轻声与环境声样本选择，不表示已验证某一组参数能同时消除漏检和误触发。
分段缓存按确认时长保留音频，避免增加起声等待后丢失句首，或增加停顿等待后提前触发缓存上限。
保存此配置沿用现有非文本配置更新流程，会关闭当前语音通道；重新开启后应用新参数。

- `page()` 和 `session_status()` 提供分页历史与会话状态。
- `task_page()` 和 `task()` 提供任务历史与状态。`cancel_task()` 与 `steer_task()` 定向控制任务，`forget_task()` 释放终态缓存。
- `open_voice_input()` 返回通道标识、通道令牌与音频参数。`upload()` 接收按序编号的单声道 PCM16LE，`take_audio()` 交付播放数据，`playback()` 接收实际播放进度。
- `heartbeat()` 续租语音通道，`close_voice()` 关闭通道并取消其识别与合成。心跳过期或上传重试耗尽也会释放通道。

详细对象和文件职责见 [Orchestrator / Executor 任务边界](../docs/orchestrator-executor-task-refactor.md)。
