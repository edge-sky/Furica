# 主对话与消息数据流

Furica 使用一个主对话。消息由稳定的 UUID 标识，按全局 `sequence` 排序。用户输入、事件和最终回复携带模型自动生成的话题标签，同一消息可以属于多个话题。

## 上下文组装

输入先写入主对话日志。Route 读取目标和它之前最多十条完整消息。Router 将用户输入固定交给 Main，后台结果按 [`direct`、`wait` 或 `ignore`](router-event-driven-proposal.md) 分发。只有 `direct` 入队。标签集合与当前 Main 完全一致的输入可插队，其余按到达顺序等待。

用户输入优先加载此前同话题的 `wait` 结果，实际选中的结果在 `main_inputs` 标记为已消费。普通历史从已消费输入和 Main 最终回复中按共同标签数量及新近程度选取。选中的历史按全局序列排列并受消息数、字节数限制。回复先继承输入标签，最终结果再进行一次标签分类。每次 Agent 调用复制发起任务当时的标签，后续分类只影响对应的主对话消息。[召回实现](../furica-orchestrator/src/infrastructure/sqlite/memory.rs)

## SQLite 与交付

`messages` 保存消息 ID、全局序号及完整 JSON。标签与分发决定分别保存在 `tags` 和 `route` 中。历史接口 `page(tag, "messages", offset, limit)` 支持精确匹配一个标签，省略标签返回可见时间线。新后台事件不直接展示。忽略的事件仅保留分发凭据。`runs` 记录实际 Agent、工作区、`sessionId`、标签和调用状态，支持 `page(tag, "runs", offset, limit)` 查询。`tool_calls` 保存主模型的工具调用。[数据库读写](../furica-orchestrator/src/infrastructure/sqlite/journal.rs)

Executor 用 `pending_messages()` 交付最早未确认的一组记录。Orchestrator 将记录与接收凭据写入同一事务，提交后确认序号。已受理的 ACP 任务在确认后启动 Agent，每次运行创建新的临时协议上下文。重启会将未完成运行标记为中断，待答问题只存在于运行时。[运行管理](../furica-executor/src/conversation/application/manager.rs)

v9 清理旧 Agent 运行、消息、工具明细、问答及关联的任务接收凭据。主对话输入、最终回复、标签和输入队列继续保留。[迁移实现](../furica-orchestrator/src/infrastructure/sqlite/migrate_journal.rs)
