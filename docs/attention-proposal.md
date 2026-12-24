# Furica 当前关注事项

关注事项是 Furica 判断当前尚未完成的事。用户在 UI 中忽略某一项后，列表立即更新，忽略事件入队，随下一次 Main 执行注入上下文。

## 交互

[对话页](../furica-shell/ui/index.html)有关注事项时显示「正在关注」和数量。展开后，每行显示目标、当前进展和「忽略」。

| 正在关注 | 当前进展 | 操作 |
| --- | --- | --- |
| 确定发布范围 | 等你确认是否包含 Windows 版 | 忽略 |
| 确认 macOS 安装包能否发布 | 等待签名检查 | 忽略 |

点击「忽略」后，事项状态和忽略事件一起保存。成功后移除该行，失败时保留并允许重试。默认只在列表中反馈。

## 事项维护

会话连续静默满 1 分钟后，[协处理模块](coprocessing-proposal.md)结合对话和当前列表，新增未完成事项、更新进展或移除已完成事项。等待用户决定的事即使没有后台任务，也可以留在列表中。

每个事项有独立标识。用户忽略后，Furica 停止主动跟进该项。旧进展不能重新打开它，已启动的任务继续执行。

## 忽略事件

忽略操作不调用 Route 或 Main，也不插入正在执行的轮次。下一次由用户输入或其他事件触发 Main 时，一并提供待处理的忽略事件，无需匹配话题标签。

1. [Shell](../furica-shell/ui/application/attention.js) 按事项标识提交操作。[Router](../Architecture/furica-orchestrator/router/application/coprocessing.mmd) 协调关注事项模块，在同一事务中标记已忽略并保存包含事项标识和标题的事件。重复点击只生效一次。
2. [忽略事件](../furica-orchestrator/src/infrastructure/sqlite/attention.rs)以「待注入」状态入队。[调度器](../furica-orchestrator/src/router/application/conversation.rs)只选择可启动 Main 的输入，重启后也不会因忽略事件单独启动 Main。
3. 新一轮 Main [装配上下文](../furica-orchestrator/src/infrastructure/sqlite/memory.rs)时，按操作顺序将忽略事件放在本轮输入之前。只标记实际注入的事件为已消费，后续轮次不再重复注入。

## 验收场景

用户在 Furica 空闲时忽略「确定发布范围」。该行消失，Furica 保持静默。重启后用户询问天气，Main 在回答前收到一次忽略事件，之后不再追问是否包含 Windows 版。同属「发布」话题的 macOS 签名检查继续跟进。
