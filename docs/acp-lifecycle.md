# ACP 会话与连接生命周期

Executor 通过 `SessionManager::with_agents` 接收 Orchestrator 构造的 `AgentBinding`：稳定标识、说明、执行器实例和工作区候选。每个 `WorkspaceOption` 包含稳定标识、用途说明与绝对路径。程序工作区仍由 Orchestrator 管理，Executor 只使用所选候选路径作为 ACP `cwd`。

主模型的 `prepare_run` 必须提供 `agent_id`、`workspace_id`、`prompt`。Executor 校验组合并将 Agent 与路径固定在既有 `AcpSession` 上。后续轮次使用 `prepare_next_run`，不重新选择绑定。候选说明通过工具定义传给模型。准备阶段没有进程或协议副作用，仍由 Orchestrator 保存并确认消息后调度，重复确认不重发任务。

Orchestrator 的 `Components.agents` 可以注入多个绑定。当前 bootstrap 继续把既有单 Agent 配置和 `config.workspace` 构造成一个 `default` 工作区候选；这只是当前 Orchestrator 的构造策略，Executor 不再依赖程序工作区。原有 `SessionManager::new` 保留为单 Agent／默认工作区的便捷入口。

ACP 适配器以执行器实例为连接复用边界。首次申请串行完成启动、初始化和认证。支持 `sessionCapabilities.close` 的连接可承载多个会话，按照远端 `sessionId` 路由更新、权限请求与表单请求；回答继续使用原始请求响应器。不支持关闭能力时，每个会话独占进程，进程退出后才确认清理。

目前共享连接上的 prompt 保守串行，不根据关闭能力推断 Agent 支持跨会话并发。等待执行槽的轮次可独立取消；会话关闭和问题回答不需要取得执行槽。

一轮完成不会关闭会话。打开或正在创建的会话持有连接使用权，包括等待下一轮、等待回答和排队中的会话。最后一个会话释放后才启动连接空闲计时；申请和回收在同一锁下决定，进入回收的连接不能再分配。

模型显式关闭后，Executor 先记录 `Closing`。远端成功关闭，或独占进程退出后，才记录 `Closed`。远端关闭失败会记录错误并通知模型；连接停止接收新会话，其他已有会话可以继续，最后一个会话结束后回收进程，再确认清理。连接异常断开会中断关联的未完成轮次、取消待回答问题，并保留已收到的消息；不会恢复会话或重发指令。空闲会话的断线和关闭结果同样通知主模型。

`SessionManager::shutdown` 只清理自己的会话；程序退出由 Orchestrator 调用每个执行器的 `Executor::shutdown`，等待其全部进程释放。丢弃单个 `run_session` future 会触发该会话的异步清理，不终止同连接的其他会话。

行为测试位于 `furica-adapters/tests/acp_connections.rs`、`furica-adapters/tests/acp.rs` 和 Executor 的 `tests/behavior`，覆盖共享与独占进程、工作区与消息归属、原请求回答、取消、丢弃、空闲回收竞争、关闭失败、断线传播、管理器隔离，以及保存确认后的幂等执行。真实 Agent 的协议兼容性仍通过需要 `FURICA_ACP_COMMAND` 的显式集成测试验证。
