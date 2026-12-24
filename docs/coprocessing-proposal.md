# 协处理模块

[协处理模块](../Architecture/furica-orchestrator/router/application/coprocessing.mmd)归属 Orchestrator 的 Router 应用层，负责在对话满足条件后异步执行维护任务。首批任务为关注事项维护和长期记忆提炼。

## 触发条件

| 任务 | 何时触发 | 处理范围 |
| --- | --- | --- |
| [关注事项维护](attention-proposal.md) | 会话连续静默满 [1 分钟](../furica-orchestrator/src/attention/domain.rs) | 结合尚未处理的对话和已有事项，识别新增、进展和完成情况 |
| [长期记忆提炼](../furica-orchestrator/src/memory/domain.rs) | 待回顾的完整用户轮次累计达到 10 轮 | 沿用现有偏好、教训和技能提炼规则 |

Main 空闲且没有待执行输入时开始静默计时。收到新输入或 Main 开始执行时取消计时，下次空闲时重新计时。每段静默最多触发一次关注事项维护，没有未处理的对话时跳过。

[完整用户轮次](../furica-orchestrator/src/router/application/output.rs)按用户发起并收到完整回复的 Main 轮次计数，同轮补充输入合计一轮。

## 模块分工

| 归属 | 职责 |
| --- | --- |
| [会话处理](../furica-orchestrator/src/router/application/conversation.rs) | 向协处理模块报告会话活动、空闲状态和完成轮次 |
| [协处理协调](../furica-orchestrator/src/router/application/coprocessing/mod.rs) | 管理静默计时、异步启动、同类任务互斥和取消 |
| [关注事项维护](../furica-orchestrator/src/router/application/coprocessing/attention.rs) | 组织对话与当前列表，按关注事项领域规则提交变更 |
| [记忆回顾](../furica-orchestrator/src/router/application/coprocessing/memory.rs) | 读取回顾批次、提炼记忆、合并或重写记忆并保存技能 |
| [任务协调](../furica-orchestrator/src/router/application/tasks.rs) | 复用现有 Executor 提交与回调，协处理结果交回对应任务，不触发 Main 回复 |

## 执行规则

- 每类任务独立记录进度，同类任务同时只运行一个。运行期间的新触发合并到本次成功后复查。新对话会取消上一次静默留下的复查请求。
- 任务只确认已成功保存的处理范围。失败或取消时保留未处理内容，下一次触发时重试。[记忆回顾记录](../furica-orchestrator/src/infrastructure/sqlite/long_term.rs)继续独立计数。
- 用户忽略事项立即生效。协处理提交时以最新状态为准，不能用较早的结果恢复已忽略事项。忽略事件仍由下一轮 Main 消费。

## 验收场景

第 10 轮完整用户对话结束时触发记忆提炼。会话空闲 50 秒后用户再次发言，计时取消。新一轮回复结束后连续静默满 1 分钟，触发一次关注事项维护。继续静默不重复触发。
