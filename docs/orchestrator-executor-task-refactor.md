# Orchestrator / Executor 任务边界

本轮以 `Architecture/furica-orchestrator` 与 `Architecture/furica-executor` 为职责依据。默认 Shell 使用无 Session 的输入入口。

Executor 的 `tasks` 按 domain、ports、application 组织。`TaskRequest` 分为 Generate、Transcribe、Synthesize 和 Acp。提交时传入所用能力与执行限制。Executor 不读取业务 Session，不决定输入归属，不访问数据库。Generate 通过 `TaskCallback::tool_request` 提交工具请求，按调用 ID 将工具结果交回当前模型轮次。speak、ACP 与子任务的结果是受理凭据或拒绝原因；同步工具返回本次结果。Steering 在当前调用及其工具交换结束后进入后续上下文；任务结束后拒绝补充指令。每条完整模型或工具记录通过回调交付，收到对应序号的保存确认后才继续。流式 TTS 保持逐块输出，合成完成后等待真实播放进度；上传与播放分别运行。

Router 负责消息分类、Route 任务提交和单活 Main 的调度。等待队列在 SQLite 中按顺序保存消息 ID。标签集合与当前 main 的起始输入完全相同的消息可插队。Executor 在启动 main 或消费插队 ID 时回调编排层读取最新相关记忆。

音频入口由 Orchestrator 持续接收 PCM，并使用 VAD 确定保留原始 PCM 的片段。每个片段提交 Transcribe 任务，Orchestrator 收到 transcript 后调用同一个 Router 输入流程；回复中的 speak 工具提交独立的 Synthesize 任务。该输入、识别、推理与播放流程允许并行运行，不依赖供应商专有的双工会话。仍沿用当前 STT 的完整片段识别契约，不宣称实现逐字的流式识别。

点击打断和 VAD 起声调用同一输出打断用例。Orchestrator 先清空持有的有界音频队列，再使此次输出失效、推进 generation 并发出 `output_interrupted`；Shell 清设备缓冲并过滤迟到文本与音频。主任务继续执行。相关语音任务通过 `interrupt_speech` 得到 `SpeechInterrupted { played_ms }`，结束合成与播放等待，不伪造完整播放确认。Steering 指令及工具交换保存后，Executor 发出 `SteeringApplied`，Orchestrator 才恢复主任务下一段输出，并通过回调为下一次模型调用补充未完整播放内容。

语音交付关联回答任务、语音任务、generation、合成原文、生成样本数和实际播放进度。部分未播的原文整段标记 `not_fully_played`，保存到现有 `Message/ExecutionContext`；没有词级时间对齐。旧 generation 的反馈仅修正其原有语音记录，不推动新语音任务。Shell 在代次切换前保留完成回调并采集设备当前播放位置；设备缓冲前的节流让多余音频留在 Orchestrator 队列内。

主任务通过 `create_subtask(prompt)` 创建后台任务。子任务继承父任务的实际上下文与 ACP 工具，排除未完成的模型工具交换。子任务的完成、失败或取消生成结构化事件，携带父子任务 ID、状态、公开结果与错误。事件以 `ExecutionContext` 进入统一消息流程，由 Route 决定交给 Main、直接输出或只保留记录。

## 接口

- `Orchestrator::input(text)` 提交文字输入，完成标签判别与调度后返回，回复通过事件交付。
- 通过 `Orchestrator::open_voice_input(owner)` 创建语音通道。
- `pending_questions()` 和 `answer_question(run_id, question_id, answer)` 查询与答复用户问题。
- `task_page()` 与 `task()` 查询任务记录和状态。
- `cancel_task(id)` 与 `steer_task(id, text)` 定向取消任务或补充指令。
- `forget_task(id)` 释放仍在缓存中的终态任务，保留持久化记录。缓存满时 Executor 自动淘汰最早的终态快照，Orchestrator 查询可回退到 SQLite。
- `Orchestrator::interrupt()` 停止当前回答输出，保留主任务。`health()` 的 `primary_task_id` 表示当前运行中的主任务。
- 语音上传、播放反馈、心跳与下载继续复用原有通道接口。生成音频的 item_id 对应其任务 ID；旧 generation 的播放反馈不会改变新一代播放。

旧的 `Orchestrator::text(session_id, text)`、`Orchestrator::select`、绑定 Session 的 `Orchestrator::open_voice` 及其 IPC 路径已删除，未保留转发别名。普通对话读取全局消息历史。Executor 的 orchestration、ExecutorConfig、VoiceBackend、级联语音 worker、唤醒门控与连接音频缓冲均已删除。Components 直接持有所用模型与 ACP 能力，不再装配 legacy backend 或 SpeechPolicy。

## 持久化与配置

SQLite 的 `main_inputs` 记录等待、分派和消费状态，`task_runs` 和 `task_records` 保存任务状态与有序记录。消息保存与入队在同一事务提交。启动时恢复尚未消费的 ID，已开始执行的任务保留终态记录。Agent 调用记录继承任务标签，详细历史由原 Agent 通过 ACP 提供。

数据目录的 `router-prompts.toml` 通过 `tag` 覆盖标签提示词，通过 `route` 覆盖后台分发提示词。两种模板都使用 `route` 模型。详见 [Router 分发规则](router-event-driven-proposal.md)。

主模型的原有 system-prompt.toml 和供应商能力契约保持兼容。旧模型的 opaque continuation 不会用于不匹配的模型作用域。

## 验证

`furica-executor/tests/tasks.rs` 覆盖任务并发隔离、取消、Steering、多轮工具交换、记录保存屏障、STT、流式 TTS、真实播放确认、超时与缓存容量。

`furica-orchestrator/tests/routing.rs` 覆盖标签继承、结果二次标注、10 条消息的历史窗口、提示词重载、语音识别与播放。

`furica-orchestrator/tests/primary.rs` 覆盖标签集合完全匹配插队、不同标签 FIFO、出队读取最新结果、重启恢复、子任务事件以及输出打断。

ACP、配置热更新、语音租约、凭证和 SQLite 测试沿用内嵌调用的统一输入与任务路径。

本次精简还删除了 Orchestrator 的已选 Session 状态、单会话 manager/receiver/runtime、旧配置校验与 SpeechPolicy。RuntimeLimits 不再包含旧语音运行时专用的 connect_timeout_ms、idle_timeout_ms；模型连接超时与 ACP 空闲超时仍保留在各自能力配置中。
