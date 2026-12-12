# Orchestrator 设计

[系统总览](../Architecture/overview.mmd) 中的 Router 位于 Orchestrator 内。Shell 通过 [Orchestrator](src/facade/application/mod.rs) 提交输入并订阅输出。Executor 通过 [任务回调](src/router/application/tasks.rs) 交付记录和响应。

| 模块 | 职责 |
|---|---|
| [router/domain](src/router/domain.rs) | 用户输入、任务用途、Route 决定与公开结果 |
| [router/application](src/router/application/mod.rs) | 事件分发、Main 调度、工具受理、语音、ACP 问答与生命周期 |
| [configuration](src/configuration/application/mod.rs) | 配置约束与模型选择 |
| [prompts](src/prompts/application.rs) | 生成系统和 Route 提示词 |
| [infrastructure](src/infrastructure/mod.rs) | 装配能力、音频分段、配置和记录存储 |

[分发规则与验收](../docs/router-event-driven-proposal.md) 定义两类入口和三种后台动作。[主对话与消息数据流](../docs/session-data-flow.md) 描述上下文召回与恢复。

仅更新模型时，运行中的任务保留原模型。其他配置更新先构建候选资源，再停止旧任务并保存记录。[资源替换](src/router/application/configuration.rs)与[退出](src/router/application/lifecycle.rs)都等待执行器和语音通道清理。
