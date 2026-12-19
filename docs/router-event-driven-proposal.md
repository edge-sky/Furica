# Router 事件驱动方案（已确认）

[系统总览](../Architecture/overview.mmd) 中，Shell 提交用户输入，Executor 提交执行器响应。Router 统一决定用户输出和执行器任务。

## 入口

| 来源 | Router 接收内容 |
|---|---|
| [Shell](../furica-orchestrator/src/router/application/interaction.rs) | 文字、语音起声、完整语音段、打断、补充指令、播放反馈和用户答复 |
| [Executor](../furica-orchestrator/src/router/application/tasks.rs) | 执行记录、文本、音频、工具请求、Agent 事件和最终确认的任务状态 |

## 分发规则

Router 先匹配事件类型和任务用途。需要语义判断时，提交一次 [Route](../furica-orchestrator/src/router/application/conversation.rs)，使用 `route` 模型，读取目标及其[之前最多十条完整消息](../furica-orchestrator/src/infrastructure/sqlite/memory.rs)。Route、Main 和 Subtask 都使用 [Generate](../furica-executor/src/tasks/ports.rs)。

| 信息 | Route 的职责 | Router 的处理 |
|---|---|---|
| 文字和有效转写 | 生成标签 | 固定进入 Main，忽略模型提供的动作 |
| 后台业务结果 | 同时生成标签和动作 | 执行一项合法动作，动作缺失或非法时报告失败 |
| Main 最终回复 | 补充标签 | 继承输入标签，交付回复后推进队列 |
| Route 响应 | 无 | [校验](../furica-orchestrator/src/router/domain.rs)并关联原消息，结束判断 |
| 文本增量、音频与播放反馈 | 无 | [按输出代次交付](../furica-orchestrator/src/router/application/output.rs)或核对进度 |
| 工具、控制与记录 | 无 | 受理任务、控制原任务或保存后确认 |

用户输入“生成周报”时，Route 只需返回 `{"tags":["周报"]}`。后台任务返回“周报已生成”时，Route 可返回 `{"tags":["周报"],"action":"output"}`。用户看到原任务的“周报已生成”。

| 动作 | 用户输出 | Main 队列 |
|---|---|---|
| `main` | 由 Main 处理 | 空闲时取队首，运行中标签集合完全一致可插队，其余先进先出 |
| `output` | 展示一次原任务的公开结果 | 不入队 |
| `ignore` | 只保留记录 | 不入队 |

[SQLite](../furica-orchestrator/src/infrastructure/sqlite/journal.rs) 在同一事务保存标签、分发决定及队列变更。消息按接收顺序处理，以原 ID 去重。恢复时只调度未消费的 Main 输入。打断、播放反馈与保存确认独立于 Route。

## 工具与 ACP

[工具请求](../furica-orchestrator/src/router/application/tools.rs) 携带原任务 ID、调用 ID、工具名和参数。`prepare_run`、ACP 查询、`create_subtask` 和 `speak` 只返回受理凭据或拒绝原因。Main 的配置与工作区工具直接返回本次结果。Executor 按调用 ID 完成本轮工具交换。Router 按[最终确认的任务状态](../furica-executor/src/tasks/application/mod.rs)分发一次业务结果。

[ACP 任务](../furica-executor/src/tasks/application/acp.rs) 等待运行记录保存确认后启动 Agent。进度、提问和终态沿原任务返回。[权限请求交给用户](../furica-orchestrator/src/router/application/acp.rs)，普通问题先交给 Main。Main 缺少信息时转交用户。答复按运行 ID 和问题 ID 返回，过期或重复答复会被拒绝。

## 回归验证

| 场景 | 用例 |
|---|---|
| 文字与有效转写、回复补标 | [routing.rs](../furica-orchestrator/tests/routing.rs) |
| Main 插队、排队、恢复与打断 | [primary.rs](../furica-orchestrator/tests/primary.rs) |
| 三种动作、无效响应、直接输出与刷新 | [background.rs](../furica-orchestrator/tests/primary/background.rs) |
| 保存失败、幂等交付与入队回滚 | [storage.rs](../furica-orchestrator/tests/storage.rs) |
| 异步查询、权限与普通问题 | [acp.rs](../furica-orchestrator/tests/primary/acp.rs) |
| Shell 事件与答复 | [ui.test.mjs](../furica-shell/tests/ui.test.mjs) |
