# Orchestrator 与 Executor 的数据边界

> 历史设计记录。当前任务入口与模块边界以 [Orchestrator / Executor 任务边界](orchestrator-executor-task-refactor.md) 和根目录 Architecture 为准；文中旧语音运行时和显式 Session 输入接口已移除。

Orchestrator 是数据库的唯一所有者：配置、连接、表结构、事务、接收去重、历史查询全部在 Orchestrator。
Executor 没有数据库依赖或存储端口，保留会话规则、模型上下文、ACP 调度、模型工具和播放控制。
ACP 与 `speak` 仍由 Executor 的内部工具注册表供模型调用。

## 输入与运行上下文

Orchestrator 从数据库加载目标会话的六类记录，组成现有 `SessionData`，传给 `SessionManager::new`。
配置通过构造参数提供，实时文字/音频通过 `ExecutorHandle` 输入。Executor 可以在内存中保留这些数据。
业务会话 ID 稳定；每个运行管理器有独立的 `delivery_id()`，序号从 1 开始。
切换时关闭旧运行、接收剩余消息，再从数据库加载目标会话；不会把全部历史带入当前模型上下文。

## 输出与确认

`SessionEvent` 复用现有实体，完整携带发生变化的 Message、ToolCall、Session、AcpSession、Run、Question。
这些实体已经包含所属会话、任务/工具依赖、消息顺序、状态和时间信息；Orchestrator 无需反查 Executor 快照。
同一业务变更的相关记录作为一组返回，不引入通用 CRUD 对象。

1. Orchestrator 先订阅 `messages_available()`，再读取 `pending_messages()`。
2. Executor 返回最早未确认的 `(sequence, Vec<SessionEvent>)`，读取不移除。
3. Orchestrator 将该组记录与 `(delivery_id, sequence, content)` 接收凭据放入同一 SQLite 事务。
4. 提交成功后调用 `acknowledge_messages(sequence)`。提交失败时保留原组，后续重复接收。
5. Executor 只在确认后调度该组中仍有效的 Prepared Run；重复确认、取消和归档不会重启任务。

通知可以合并，但待交付组不会被通知覆盖。序号必须有序确认；同一序号不同内容或断序在 Orchestrator 拒绝。
Executor 不淘汰未确认组；Orchestrator 必须持续接收，长期存储故障会增加待交付数据的内存占用。
Orchestrator 接收锁覆盖提交与确认，即使调用方取消也由后台工作完成这一过程。

可靠性范围是当前进程内的保留、重试、有序确认，以及数据库事务接收的幂等性。
Executor 未交付队列在内存中，进程异常退出前尚未提交的输出无法恢复。数据库已提交记录可恢复，
但不会自动重放 ACP 外部副作用。这里没有增加跨进程事务日志或通用消息中间件。

音频继续使用 `PlaybackChunk`，依赖 item_id、content_index、generation 与播放位置组织。
Orchestrator 转发音频并回传实际播放进度；本次数据库边界重构不增加音频存档或断点续传。
`subscribe()` 广播和 HTTP SSE 仅作 UI 通知，滞后后查询 Orchestrator 数据库。

## 数据库组织与恢复

Orchestrator 的 `infrastructure/sqlite/sessions.rs` 按 sessions、messages、acp_sessions、runs、tool_calls、questions
组织完整实体；HTTP 列表按需分页查询，items 和 total 来自同一读事务。
查询前接收当前 Executor 已产生的消息，模型原始 continuation 不进入 HTTP 消息投影。
`Orchestrator::query` 仅作显式诊断/导出，HTTP 不依赖全量导出。

数据库格式为版本 4，拒绝历史版本，不做旧 snapshot 或 sessions.json 迁移。
启动逐会话加载并校验，Executor 将未完成 Run 标记 Interrupted、连接标记 Disconnected、待回答问题取消，
补全缺失的主模型工具结果，再通过同一可靠输出通路把归一化记录交给 Orchestrator。
导入不恢复进程，不重复执行旧任务。完整上下文只在初始化/选择时交换，日常变更按记录交付。

## 实现与验证入口

- Executor 交付契约：`furica-executor/src/sessions/application/manager.rs`。
- 内存及完整记录输出：`state.rs`、`acp_records.rs`。
- Orchestrator 接收协调：`furica-orchestrator/src/facade/application/delivery.rs`。
- 数据库组织与分页：`furica-orchestrator/src/infrastructure/sqlite/sessions.rs`。
- Executor 可靠交付测试：`furica-executor/tests/behavior/session_data.rs`。
- Orchestrator 事务故障、去重、隔离测试：`furica-orchestrator/tests/storage.rs`。
- ACP 完整消息/结构化工具结果测试：`furica-adapters/tests/acp.rs`。
