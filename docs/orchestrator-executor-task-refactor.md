# Orchestrator / Executor 任务边界

本轮以 `Architecture/furica-orchestrator` 与 `Architecture/furica-executor` 为职责依据。默认 Shell 使用无 Session 的输入入口。

Executor 的 `tasks` 按 domain、ports、application 组织。`TaskRequest` 分为 Generate、Transcribe、Synthesize；提交时传入所用能力与执行限制。Executor 不读取业务 Session，不决定输入归属，不访问数据库。Generate 在同一个任务内执行多轮模型与工具调用。Steering 在当前调用及其工具交换结束后进入后续上下文；任务结束后拒绝补充指令。每条完整模型或工具记录通过回调交付，收到对应序号的保存确认后才继续。流式 TTS 保持逐块输出，合成完成后等待真实播放进度；上传与播放分别运行。

Orchestrator 的 `facade/application/routing` 负责判断上下文、Session 选择、临时澄清、临时总结与描述维护。SessionManager 是 Orchestrator 持有的现有记录与 ACP 执行能力；只经 Orchestrator 提供的工具能力进入任务。Executor 不依赖它。Orchestrator 维护唯一主任务标志：用户输入时已有运行中的主任务，直接 Steering，不再次判断 Session 归属；没有运行中的主任务时，先由 Router 判别归属，再提交主任务并更新标志。归属判断、提交和标志发布串行，任务完成、失败或取消后允许新建。后台子任务和内部任务仍可并发。Router 读取当前可用描述，描述生成不持有会话锁；保存前校验上下文未变化，避免旧维护结果覆盖新交互。

音频入口由 Orchestrator 持续接收 PCM，并使用 VAD 确定保留原始 PCM 的片段。每个片段提交 Transcribe 任务，Orchestrator 收到 transcript 后调用同一个 Router 输入流程；回复中的 speak 工具提交独立的 Synthesize 任务。该输入、识别、推理与播放流程允许并行运行，不依赖供应商专有的双工会话。仍沿用当前 STT 的完整片段识别契约，不宣称实现逐字的流式识别。

点击打断和 VAD 起声调用同一输出打断用例。Orchestrator 先清空持有的有界音频队列，再使此次输出失效、推进 generation 并发出 `output_interrupted`；Shell 清设备缓冲并过滤迟到文本与音频。主任务继续执行。相关语音任务通过 `interrupt_speech` 得到 `SpeechInterrupted { played_ms }`，结束合成与播放等待，不伪造完整播放确认。Steering 指令及工具交换保存后，Executor 发出 `SteeringApplied`，Orchestrator 才恢复主任务下一段输出，并通过回调为下一次模型调用补充未完整播放内容。

语音交付关联回答任务、语音任务、Session、generation、合成原文、生成样本数和实际播放进度。部分未播的原文整段标记 `not_fully_played`，保存到现有 `Message/ExecutionContext`；没有词级时间对齐。旧 generation 的反馈仅修正其原有语音记录，不推动新语音任务。Shell 在代次切换前保留完成回调并采集设备当前播放位置；设备缓冲前的节流让多余音频留在 Orchestrator 队列内。

主任务获得 `create_subtask(prompt)` 工具，返回异步后台任务 ID。子任务继承当前 Session 的完整上下文与 ACP 能力，排除未完成的模型工具交换，不直接显示或播放，也不递归创建子任务。完成、失败或取消后，事件携带 `parent_task_id`、`task_id`、`session_id`、`state`、公开 `result` 与 `error`，先保存再交给 Router。Router 可忽略，或返回带 instruction 的 `steer` / `reply`；需要响应时，当前主任务运行中则补充事件上下文，否则新建主任务。事件通过 `ExecutionContext` 进入执行，不冒充用户输入。模型选择沿用现有用途：子任务使用 reply，事件判断使用 route，不改变配置表结构。

## 接口

- `Orchestrator::input(text)` / `POST /input`：不携带 Session；完成归属与接收记录后返回，回复通过事件交付。
- `Orchestrator::open_voice_input(owner)` / `POST /voice`（省略 session_id）：不预绑定 Session 的语音通道。
- `GET /tasks`、`GET /tasks/{id}`：任务记录与状态查询。
- `POST /tasks/{id}/cancel`、`POST /tasks/{id}/steering`：取消或补充指令；Steering 的请求体为 `{ "text": "补充内容" }`。
- `DELETE /tasks/{id}`：释放仍在缓存中的终态任务；持久化记录保留。缓存满时 Executor 自动淘汰最早的终态快照，Orchestrator 查询可回退到 SQLite。
- `POST /interrupt` / `Orchestrator::interrupt()`：停止当前回答输出，保留主任务。`GET /health` 的 `primary_task_id` 表示当前运行中的主任务。
- 语音上传、播放反馈、心跳与下载继续复用原有通道接口。生成音频的 item_id 对应其任务 ID；旧 generation 的播放反馈不会改变新一代播放。

旧的 `Orchestrator::text(session_id, text)`、`Orchestrator::select`、绑定 Session 的 `Orchestrator::open_voice` 及其 HTTP/IPC 路径已删除，未保留转发别名。Session 创建仅由 Router 内部调用；历史查询保持只读。Executor 的 orchestration、ExecutorConfig、VoiceBackend、级联语音 worker、唤醒门控与连接音频缓冲均已删除。Components 直接持有所用模型与 ACP 能力，不再装配 legacy backend 或 SpeechPolicy。

## 持久化与配置

SQLite 新增 `session_routing`、`task_runs`、`task_records`；保留原有 Session 数据结构和表。任务状态、用途、归属与模型结果可查询，任务记录按序去重；业务记录沿用事务接收与提交后确认。重启将未完成的任务标为 Cancelled，不重放外部副作用。配置替换与退出均停止任务、收尾 ACP 记录，再完成资源切换或释放。

数据目录可提供 `router-prompts.toml`，包含可选的 `route`、`summary`、`clarify`、`description_judgment`、`description`、`event` 字符串。每次使用重新读取；缺省使用内置提示词。route 返回三种互斥意图之一：`{"session_id":"候选 UUID"}`、`{"new":true}`、`{"clarify":true}`；描述维护判断返回 `{"update":true|false}`。event 返回 `{"action":"ignore"}`、`{"action":"steer","instruction":"..."}` 或 `{"action":"reply","instruction":"..."}`。判断结果不合法或选择了不可用候选时返回错误，不猜测归属。进程重启不恢复主任务或重放子任务事件。

主模型的原有 system-prompt.toml 和供应商能力契约保持兼容。旧模型的 opaque continuation 不会用于不匹配的模型作用域。

## 验证

`furica-executor/tests/tasks.rs` 覆盖任务并发隔离、取消、Steering、多轮工具交换、记录保存屏障、STT、流式 TTS、真实播放确认、超时与缓存容量。

`furica-orchestrator/tests/routing.rs` 覆盖无绑定输入、描述维护不递归、临时澄清与总结合并，以及原始 PCM 分段保真、播放未结束时持续接收音频并通过 Executor STT 路由。

`furica-orchestrator/tests/primary.rs` 覆盖并发输入复用主任务、失败/取消后的替换、子任务完成事件的忽略/Steering/新建回复、点击与 VAD 打断、清空音频队列、旧进度修正与新语音隔离。Shell UI 测试覆盖打断后冻结旧文本与同任务新代次恢复。

ACP、配置热更新、HTTP、语音租约、凭证和 SQLite 测试沿用统一输入/任务路径；HTTP 测试验证旧路径返回 404，语音请求中的 session_id 被拒绝。

本次精简还删除了 Orchestrator 的已选 Session 状态、单会话 manager/receiver/runtime、旧配置校验与 SpeechPolicy。RuntimeLimits 不再包含旧语音运行时专用的 connect_timeout_ms、idle_timeout_ms；模型连接超时与 ACP 空闲超时仍保留在各自能力配置中。
