# Orchestrator 设计

Orchestrator 负责内部 Session 归属、上下文组织、能力装配、配置生命周期和持久化。
Executor 通过统一 TaskScheduler 执行 Orchestrator 提交的完整请求；调度器不接收 SessionManager。

## 组织

- `configuration/application`：配置校验、提示词渲染。
- `facade/application/routing`：输入归属判断、temp 澄清/总结、描述维护、任务关联与工具能力。
- `facade/application/voice`：语音租约、上传去重/背压、音频交付与播放反馈。
- `facade/application/configuration`、`lifecycle`：候选能力切换与退出清理。
- `infrastructure/components`：所用文本、STT、TTS 和 ACP 实例的构建与释放。
- `infrastructure/audio`：持续音频的有界 PCM 分段，不执行识别或推理。
- `infrastructure/sqlite`：配置、Session 完整记录、任务记录与接收凭据。

OrchestratorState 仅保留数据目录锁、语音租约与就绪状态。
不存在已选 Session、单会话 ExecutorHandle、legacy backend 或双套运行时。

## 输入和任务

客户端通过 `Orchestrator::input(text)` 提交无 Session 输入。
已有运行中的主任务时直接 Steering；否则 Router 用 Executor 判断任务决定归属，必要时创建内部 Session 或 temp，再提交主任务并更新标志。提交与标志更新在同一接入锁内完成。
澄清完成后，先保存包含原始诉求、澄清结果和待办事项的总结，再归档 temp 并执行。
业务或澄清回复结束后异步判断是否更新描述；内部维护任务不递归触发维护。

`Orchestrator::open_voice_input(owner)` 创建语音通道。Orchestrator 持续接收音频并分段，每段提交 Transcribe 任务。
识别结果交回 Orchestrator 组织上下文，再提交 Generate 任务。speak 工具提交 Synthesize 任务。
输入和输出独立运行，合成任务等待真实播放反馈。点击和 VAD 起声统一先清 Orchestrator 音频队列，再通知 Shell 停止当前代次的音频与文本；主任务不取消。语音以 SpeechInterrupted 结束合成与等待，未完整播放的原文和进度通过 Message/ExecutionContext 保存，Steering 下一轮会补充这些上下文。旧 generation 反馈只修正原语音记录，不影响新播放。

主任务提供 create_subtask 工具；后台任务独立执行，不占用主任务标志，不直接输出。完成事件关联父子任务、Session、终态与公开结果，由 Router 判断忽略、Steering 或回复；需要响应时仍遵循主任务单活规则。子任务沿用 reply 模型选择，事件判断沿用 route，模板可通过 router-prompts.toml 的 event 键修改。

所有任务提供状态、记录和结果回调。Orchestrator 关联任务用途与内部 Session，保存后确认记录序号。
查询、取消、Steering 与播放反馈都定位到目标任务。历史查询不改变输入归属。

## 生命周期与存储

文本供应商与模型目录、默认及用途选择由 `configuration/application/models.rs` 管理。
仅更新文本模型配置时，新任务按用途覆盖或默认选择实例，现有任务保持原模型；
语音与 ACP 资源共享，不取消旧任务。其他配置更新先构建候选能力，再禁止接入、取消任务并清理 ACP，保存剩余记录。
成功后才保存/发布配置；失败保持未就绪，可显式 reload 重试。
进程退出同样等待任务回调、执行器清理和记录接收完成。

SQLite 保留配置和六类业务记录表，新增 session_routing、task_runs、task_records。
业务完整记录与接收凭据在一个事务内提交，随后确认；失败不会启动未保存的 Prepared ACP run。
导入时将未完成执行标为 Interrupted，任务重启标为 Cancelled，不重放副作用。

系统提示词来自数据目录 system-prompt.toml，判断提示词可通过 router-prompts.toml 调整。
Shell 在进程内直接调用 Orchestrator。语音资源通过通道标识和通道令牌验证归属。

完整接口与验证边界见 [Orchestrator / Executor 任务边界](../docs/orchestrator-executor-task-refactor.md)。
