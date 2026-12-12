# Architecture 绘图规则

[系统总览](overview.mmd) 展示事件驱动架构。[Router 更新方案](../docs/router-event-driven-proposal.md) 定义分发规则与验收场景。各 crate 的模块图记录当前实现。

## 层级与封装

1. **一图一个范围。** 根图展示用户、Shell、Router、Executor 与各项能力的关系。模块总图只描述直接子模块，不展开孙级模块。
2. **内层屏蔽细节。** 父图把子模块画成单个节点，只标职责及可观察的输入、输出、控制或依赖。内部判断、状态、算法、协议、配置字段和存储结构下沉到所属模块。
3. **外部只走边界。** 当前范围外的模块统一标为 `external` 边界节点，不展开其内部。跨模块交互在最近共同父层定义，两侧内部图只引用相应边界。
4. **总图与叶图分工。** `flow.mmd` 是模块入口。叶图只描述模块关系，具体规则写入对应文档。直接子模块可以对应目录或单个 `.mmd` 文件。
5. **按职责组织。** 沿用现有模块，复杂模块才继续拆分，不为层数对称增加模块。领域规则、应用编排、基础设施各归其所有者。Shell 的 `ui`、`application`、`platform` 对应前端、Tauri 应用包装和平台适配。仅作导出或装配的目录层可以折叠，但须在图的范围中说明代码映射；不能借此展开外部模块。
6. **规则只维护一处。** 父图保留边界契约和下钻链接；路由、任务、语音、配置和协议规则在所属图维护。专题图也不得同时展开多个模块的内部流程。
7. **标注证据与状态。** 每图标注 `范围`、`上层`、`依据`，有细分时标注 `下钻`。证据使用仓库根目录相对路径，导航使用当前图相对路径。未实现部分标为“规划”或“预留”，同时使用 `future` 样式。
8. **不借绘图新增设计。** 新模型、中间对象或契约设计仍须先向用户确认；本次仅复用已有定义。

边上的文字说明交互语义，不罗列被调用方的内部步骤。虚线只表达图中注明的依赖或规划。

## 阅读入口

| 范围 | 总图 |
| --- | --- |
| 系统 | [overview.mmd](overview.mmd) |
| Shell | [furica-shell/flow.mmd](furica-shell/flow.mmd) |
| Orchestrator | [furica-orchestrator/flow.mmd](furica-orchestrator/flow.mmd) |
| Executor | [furica-executor/flow.mmd](furica-executor/flow.mmd) |
| Adapters | [furica-adapters/flow.mmd](furica-adapters/flow.mmd) |
| Local | [furica-local/flow.mmd](furica-local/flow.mmd) |

## 关键规则的位置

| 规则 | 所属图 |
| --- | --- |
| 用户交互、持续语音、暂停收音、回复模型快捷选择 | [Shell UI](furica-shell/ui/app.mmd) |
| 配置表单、草稿、字段错误与路径选择 | [Shell 设置](furica-shell/ui/application/configuration.mmd) |
| 设备采集、真实播放与代次过滤 | [Shell 语音包装](furica-shell/application/voice.mmd) |
| Router 统一分发 | [Router](furica-orchestrator/router.mmd) |
| 消息分流与 Main 调度 | [会话处理](furica-orchestrator/router/application/conversation.mmd) |
| 上下文、固定任务模型、回调、保存确认与控制 | [任务协调](furica-orchestrator/router/application/tasks.mmd) |
| 子任务与后台结果 | [子任务事件](furica-orchestrator/router/application/events.mmd) |
| ACP 任务与用户问答 | [ACP 分发](furica-orchestrator/router/application/acp.mmd) |
| 输出、打断与播放反馈 | [输出打断](furica-orchestrator/router/application/output.mmd) |
| 语音采集与识别 | [语音编排](furica-orchestrator/router/application/voice.mmd) |
| 供应商与模型选择、独立 STT/TTS、VAD 参数 | [配置规则](furica-orchestrator/configuration/flow.mmd) |
| 保存、热更新与显式重载 | [配置用例](furica-orchestrator/router/application/configuration.mmd) |
| v4–v8 到 v9 的数据迁移与结构化读写 | [配置存储](furica-orchestrator/infrastructure/sqlite/configuration.mmd) |
| 提示词策略与模板 | [提示词](furica-orchestrator/prompts/flow.mmd) |
| 并发任务、多轮执行与 Steering 生效点 | [任务执行](furica-executor/tasks/application.mmd) |
| 文本协议转换与续接来源 | [文本适配](furica-adapters/text_model/flow.mmd) |
| VAD、ASR 与共享推理基础设施 | [本地能力](furica-local/flow.mmd) |

原 Shell 的 `interact.mmd`、`voice-flow.mmd` 和 Orchestrator 的 `task-call-flow.mmd`、`interruption-flow.mmd`、`configuration-flow.mmd` 已拆入所属层级，不保留旧图副本。

## 修改后的检查

- 父图的内部节点均为直接子模块，与下钻导航一致。
- 外部节点没有展开的子图，连线不穿透外部边界。
- 模块关系有代码或已确认的方案作为依据，规划明确标识。
- 导航与证据路径有效，Mermaid 可解析。纯文档调整不要求重跑行为测试。
