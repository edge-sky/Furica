# ACP 单次运行与连接生命周期

Executor 通过 `Conversation::with_agents` 接收 Orchestrator 构造的 `AgentBinding`：稳定标识、说明、执行器实例和工作区候选。每个 `WorkspaceOption` 包含稳定标识、用途说明与绝对路径。程序工作区仍由 Orchestrator 管理，Executor 只使用所选候选路径作为 ACP `cwd`。

[Router](../furica-orchestrator/src/router/application/tools.rs) 将 `prepare_run`、`get_execution_status`、`get_agent_history` 提交为 [ACP 任务](../furica-executor/src/tasks/application/acp.rs)。原调用只收到受理凭据或拒绝原因。运行 ID 与调用 Agent 的任务 ID 一致，查询任务有独立的任务 ID。运行记录保存确认后，执行器才启动 Agent。

[问题分发](../furica-orchestrator/src/router/application/acp.rs) 将权限请求交给用户。普通问题由 Main 先处理，信息不足时通过 `ask_user` 转给用户。答复同时校验 `run_id` 和 `question_id`。`cancel_run` 只请求取消，终态由执行器返回。

Furica 设置打开时会检测已安装的 Claude ACP、Codex ACP、Gemini CLI 和 OpenCode。检测只检查启动程序。内置 Agent 在设置中以卡片显示；「+连接 Agent」打开手动表单。保存后，手动连接也以卡片显示并可删除。配置中的 `acp` 是唯一默认项，`acp_fallbacks` 按用户配置顺序保存。旧版单 Agent 配置继续作为默认项。 设置交互参考 [Zed External Agents](https://zed.dev/docs/ai/external-agents) 和 [JetBrains ACP](https://www.jetbrains.com/help/ai-assistant/acp.html)。

Orchestrator 向模型提供默认 Agent 和软件工作区。默认及备用进程均在该目录启动，`session/new.cwd` 使用同一路径。启动失败、握手无响应或建会话前传输断开时，适配器依次尝试已配置的备用项。收到协议拒绝、认证失败或 Agent 自身任务失败时，当前会话直接报告结果。协议握手后在运行记录中保存实际 Agent ID。执行途中断线会中断当前轮次，下一次新建会话优先尝试下一个 Agent。运行时切换保留用户保存的默认设置。


ACP 适配器以执行器实例为连接复用边界。首次申请串行完成启动、初始化和认证。支持 `sessionCapabilities.close` 的连接可承载多个会话，按照远端 `sessionId` 路由更新、权限请求与表单请求；回答继续使用原始请求响应器。不支持关闭能力时，每个会话独占进程，进程退出后才确认清理。

目前共享连接上的 prompt 保守串行，不根据关闭能力推断 Agent 支持跨会话并发。等待执行槽的轮次可独立取消；会话关闭和问题回答不需要取得执行槽。

每次运行发送一个 prompt，完成后关闭临时协议上下文。支持关闭能力的 Agent 进程可以继续服务其他运行。远端关闭失败时，连接停止接收新任务，待其他运行退出后回收进程。[协议处理](../furica-adapters/src/acp/infrastructure/session.rs)

每次调用把实际 Agent 返回的 `sessionId` 和发起任务的标签快照写入 `runs`。运行结果向 Router 提交公开摘要或错误。日志仅保存问题引用，表单、权限选项和答案在运行时传递。重启后未完成调用标记为中断。程序关闭时，Orchestrator 调用各执行器的 `Executor::shutdown` 等待进程退出。[状态归并](../furica-executor/src/conversation/application/state.rs)

在「Agent 调用记录」展开详情，或由模型调用 `get_agent_history(run_id)` 时，适配器在原工作区连接原 Agent，检查 `loadSession` 能力，再用 `session/load` 接收匹配该 ID 的 `session/update`。查询完成即释放连接。Agent 不可用、历史已失效或缺少协议能力时报告读取失败。用户查询按需返回详情，模型查询只分发公开回复文本。[历史读取](../furica-adapters/src/acp/infrastructure/history.rs)

行为测试位于 `furica-adapters/tests/acp_connections.rs`、`furica-adapters/tests/acp.rs` 和 Executor 的 `tests/behavior`，覆盖共享与独占进程、工作区与消息归属、原请求回答、取消、丢弃、空闲回收竞争、关闭失败、断线传播、管理器隔离，以及保存确认后的幂等执行。真实 Agent 的协议兼容性仍通过需要 `FURICA_ACP_COMMAND` 的显式集成测试验证。
