# furica-orchestrator

Furica 桌面应用的内嵌业务编排层。组织上下文并通过 Executor 调度推理、识别和语音合成任务，
由外壳负责音频设备、权限、AEC、重采样和播放。源码仅依赖既有模块的公开接口。

[Router](../docs/router-event-driven-proposal.md) 接收用户输入与执行器响应，向 Shell 输出或向 Executor 派发任务。文字和有效语音转写固定进入 Main。子任务、ACP 运行及模型发起的查询结果按 `direct`、`wait` 或 `ignore` 分流。

`health()` 的 `primary_task_id` 标识当前 Main。主任务通过 `create_subtask(prompt)` 创建后台任务。子任务继承完整上下文及 ACP 工具，使用 `reply` 模型。`prepare_run`、ACP 查询、`create_subtask` 和 `speak` 只返回受理凭据或拒绝原因。Main 的配置与工作区工具在当前工具交换中直接返回结果。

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
`configuration.sqlite3` 同时保存配置与主对话记录，不能作为网站静态目录公开。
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
| `configuration_acp` / `configuration_acp_args` | 默认 ACP 配置及有序备用配置，每个 Agent 分别保存启动参数 |

配置表使用 STRICT 类型约束；默认值与现有配置类型一致，省略可选模块时不保存对应行。
读取在同一事务快照中组装并校验配置，不改写数据库；整份保存采用事务替换，切换协议或关闭模块不会遗留旧字段。
数据库版本为 8。版本 6 的单 Agent 及其参数会迁移到默认位置。首次打开版本 4 时，将键值配置事务迁移为结构化表。打开版本 5 时，事务移除监听和令牌列以及 Origin 表。
v9 清理旧 Agent 记录，保留主对话与配置。每次 Agent 调用记录实际 Agent、工作区、`sessionId`、任务标签与状态，详情通过 ACP 按需读取。迁移失败时回滚整个事务。
版本 4 的模型目录直接迁移。旧单模型配置按原端点、模型名和凭证转换为默认供应商及模型。
直接修改数据库只改变保存配置，不会立即更新运行实例；显式 reload 才应用。
工作区、模型、STT/TTS、ACP、提示词以及相关运行限制支持整体重建。更换工作区时先检查新目录，应用时结束旧任务和语音通道，后续任务使用新目录。
Shell 的 `update_configuration` 与显式 reload 若改变 `limits.channel_capacity` 或 `limits.context_max_bytes`，整次更新被拒绝，返回 `restart_required` 和具体字段，不保存本次其他改动。
显式 reload 遇到这些变化也会拒绝应用，但不撤销外部已经写入的 SQL。Main 的 `edit_config` 可以单独校验并写入这两项，当前进程不应用，重启后新进程从 SQLite 读取。
凭证直接从本次配置读取；供应商配置使用 `api_key`。
更换模型后保留历史的通用消息。协议专属 continuation 由供应商 ID、协议、地址、模型与协议设置自动标识来源；来源不兼容时，Orchestrator 为新任务移除旧 continuation 及依赖它的推理摘要。
启动时校验配置、加载选中能力和本地文件；云端连接/账号是否有效仍需真实调用验证。

配置校验错误携带 `field` 路径和具体的 `message`。设置页在对应字段或模块内显示文本，缺少必填项时阻止整次保存并保留草稿；未添加的供应商、未启用的 STT/TTS 或 ACP 不要求补配。

## 内置工具

Main 直接调用 `list_config`、`read_config`、`edit_config`、`list_directory`、`read_file` 和 `search_files`。子任务不提供这些工具。

数据目录中的 `config-items.toml` 定义可查询项；文件不存在时使用随包定义，内容与旧默认相同的文件不改写，自定义文件保持原样。只有与程序绑定且规则匹配的项会列出。`list_config` 返回访问方式、生效时机、pending 和允许的输入，不重复模型目录或 ACP 参数；`read_config` 返回具体值。供应商目录过大时，`target` 为供应商 id 会返回有界模型 ID 并标明截断，为 `供应商/模型` 时返回该模型。`edit_config` 只提交要改的字段。模型选择使用 provider 与 model；只有 STT/TTS 不能改 provider。已有供应商可按 id 添加或删除未被引用的模型，不能整份替换目录，也不能改地址、命令、参数、工作区或密钥。模型改动热发布成功后 pending 为 false，当前任务仍用原模型。语音、ACP 和其余限制在启动项与运行配置一致时重新加载生效；若 `channel_capacity` 或 `context_max_bytes` 尚未应用，这些保存标为 restart，Shell 的 reload 仍会拒绝。这两项本身写入数据库后重启生效。热发布的 `configuration_changed` 使用 `applied` true；待重新加载或待重启的保存使用 `applied` false。

工作区工具只接受相对路径，逐级打开且不跟随符号链接，不打开特殊文件。目录列举、文件名搜索和单页读取都有条目数、访问次数和字节上限；超过 1 MiB 的文本仍可从第一页读起。配置数据库、其 sqlite 附属文件、指向数据库的硬链接和 `.host.lock.sqlite3` 不出现在结果中。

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

Route 使用 `route` 模型，读取目标及其之前最多十条完整消息。`router-prompts.toml` 支持两种模板，均可使用 `language`、`timezone`、`workspace` 变量。

- `tag` 用于用户输入与 Main 回复，返回 `{"tags":["主题"]}`。
- `route` 用于后台结果，返回 `{"tags":["主题"],"retain":true}`。与最近三条有效用户输入有任一共同标签时，Router 直接交给 Main，否则根据 `retain` 等待同话题输入或丢弃。

## 内嵌调用

Shell 使用 `input(text)`、`open_voice_input(owner)` 和任务控制接口，通过 `subscribe()` 接收事件。
用户输入和结构化事件共用全局消息历史。SQLite 在同一事务保存标签、分发决定及进入 Main 的消息 ID。与正在运行的 main 起始标签集合完全相同的输入进入 steering，其余输入按到达顺序调度。Executor 开始任务和消费 steering 时，按共同标签数量和新近程度查询已处理记忆，按时间顺序交给模型。最终结果继承输入标签，二次判别只追加标签。

语音流由 Orchestrator 接收和分段，每段通过 Executor STT 任务识别；识别结果经保守清理后进入同一个输入流程。
`voice/domain.rs` 清理有明确分隔的“呃、额、嗯”等犹豫声，清理后为空或仅标点则直接丢弃。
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

- `page(tag, resource, offset, limit)` 分页读取全局历史。查询 messages 时可传入话题标签，精确匹配标签集合中的一项。
- `pending_questions()` 返回需要用户答复的问题。`answer_question(run_id, question_id, answer)` 将答复交回原任务。
- `task_page()` 和 `task()` 提供任务历史与状态。`cancel_task()` 与 `steer_task()` 定向控制任务，`forget_task()` 释放终态缓存。
- `open_voice_input()` 返回通道标识、通道令牌与音频参数。`upload()` 接收按序编号的单声道 PCM16LE，`take_audio()` 交付播放数据，`playback()` 接收实际播放进度。
- `heartbeat()` 续租语音通道，`close_voice()` 关闭通道并取消其识别与合成。心跳过期或上传重试耗尽也会释放通道。

详细对象和文件职责见 [Orchestrator / Executor 任务边界](../docs/orchestrator-executor-task-refactor.md)。
