# Executor 编排与平级功能模块

> 历史设计记录。当前任务入口与模块边界以 [Orchestrator / Executor 任务边界](orchestrator-executor-task-refactor.md) 和根目录 Architecture 为准；文中旧语音运行时和显式 Session 输入接口已移除。

> 历史设计记录：数据库边界与交付方式以 [当前数据流](session-data-flow.md) 为准，本文旧快照/存储接口不再适用。

> 历史设计记录。当前 Session 建模、编排层数据边界和公开入口以 [Session 数据流](session-data-flow.md) 为准；ACP 实现已迁至 furica-adapters。

日期：2026-10-17。已按确认的边界实施，并按 [DDD 模块内分层](ddd-organization.md) 整理文件。

## 调用与依赖

运行时调用：编排模块 → STT / Text Model / TTS 功能模块 → 编排层注入的适配器。
三个功能模块互不调用，均可脱离会话独立使用。适配器编译依赖 Executor 的契约；语音与模型用例不依赖供应商实现。

## 当前代码位置

| 位置 | 职责 |
| --- | --- |
| `orchestration/mod.rs`、`domain.rs` | 会话公共入口、ExecutorState 与领域规则 |
| `orchestration/application/mod.rs`、`events.rs` | Executor 应用入口、通道句柄与应用通知 |
| `orchestration/ports.rs` | 级联与全双工共用的会话端口、命令与事件契约 |
| `orchestration/application/runtime/` | 会话事件循环、授权顺序、输入与播放调度、任务工具分发、结果播报 |
| `orchestration/application/runtime/session.rs` | 标准会话句柄、通道创建和收发、释放取消 |
| `orchestration/application/cascade/worker.rs` | 轮次队列、历史消息、工具结果等待、整轮超时与取消 |
| `orchestration/application/cascade/inference.rs` | 单轮 STT → 模型 → TTS 的衔接与分支 |
| `stt/domain.rs`、`ports.rs`、`application.rs` | STT 契约、完整语句与增量缓冲上限检查、转写调用及文本上限 |
| `text_model/domain.rs`、`ports.rs`、`application.rs` | 文本模型契约、单次调用、消息预算和工具批次检查 |
| `tts/domain.rs`、`ports.rs`、`application.rs` | TTS 流契约、音频校验、累计时长限制、完整收集 |
| `input/`、`playback.rs` | 输入能力与播放契约 |
| `tasks/domain.rs` | ACP session、执行轮次、问题与回答的领域规则 |
| `tasks/ports.rs` | `TaskExecutor`、`SessionInput`、`ExecutionEvent` |
| `tasks/application/manager.rs` | TaskManager 的调度、问答、取消、恢复与会话绑定 |
| `tasks/infrastructure/acp.rs` | ACP 长连接、多轮 prompt、permission/elicitation 与超时 |
| `tasks/infrastructure/sqlite.rs` | session、run、question 快照与旧表迁移 |
| `furica-adapters/src/` | 鉴权、请求编码、传输与协议状态、转换成 Executor 结果 |

会话与轮次的业务编排集中在 `orchestration`。
编排内部仍区分会话控制与轮次控制，并使用异步工作任务；它们负责不同范围的状态。
等待模型或网络调用时，会话事件循环仍可接收输入、打断和退出。
未增加统一状态大枚举、能力服务对象、模型管理器或新的事件体系。

## 单次调用与业务决策

- STT 返回最终文本，空白转写是否结束本轮由编排决定。
- Text Model 返回文本或工具请求；功能模块不执行工具，也不自动继续生成。
- 编排选择工具，处理回填，并在同一批工具结果收齐后继续调用模型。
- TTS 处理输入和音频流；编排决定是否合成、何时交付播放，以及何时使旧播放失效。
- 独立调用者提供消息、工具和上限，并管理截止时间；语音编排保留原有整轮 `inference_timeout`。
- 单次能力调用与 TTS 流消费均响应取消；适配器仍须遵守 future/stream 释放契约。
- ACP session、执行轮次与供应商协议状态各由对应模块管理；编排只消费 TaskManager 发布的事实。

TTS 的完整结果收集属于 Executor 功能模块，适配器只实现流式接口。
保留完整成功后才提交文本和音频的语音流程；中途失败不交付部分合成音频。
级联与全双工语音共同使用 `orchestration` 下的 `VoiceBackend`/`VoiceSession` 契约。
`PlaybackPosition` 与播放交付对象一起位于 `playback`。

## ACP 任务与会话

一个 base model 会话（`Actor.epoch`）可以绑定多个 ACP session。每个 ACP session
拥有一个 agent 进程，可执行多轮 prompt；同一 session 内轮次串行，不同 session 并行。
`TaskManager` 保存 session、run、question 的执行事实和归属，不复制对话 history。

模型工具：

- `start_task(prompt)`：新建 ACP session 并提交第一轮。
- `continue_task(session_id, prompt)`：在同一 session 提交下一轮。
- `get_task_status(session_id)`：读取 session、轮次和待回答问题。
- `answer_task_question(question_id, action, content)`：回答、拒绝或取消问题。
- `cancel_task_run(session_id)`：取消当前轮次，session 保持可用。
- `close_task(session_id)`：关闭 session 并释放进程。

反馈路径：

```text
SessionUpdate          -> ExecutorEvent::Task(Progress)      编排层展示，不进模型
RunFinished            -> TaskEvent::RunChanged         终态进入模型
permission/elicitation -> TaskEvent::QuestionAsked       进入模型，答案走原请求
question timeout       -> TaskEvent::QuestionResolved    模型看到 Expired/Cancelled
```

只有 `conversation_id == Actor.epoch` 的终态 run、问题和必要的问题结束状态进入模型。
原始 `SessionUpdate`、旧会话事件和 session 生命周期只进编排层与持久化。

会话结束调用 `TaskManager::detach_conversation`：拒绝新轮次，取消未处理问题；
已经接受的运行中和排队轮次继续到停止，队列清空后释放 ACP session。
进程重启后，未完成 session 标记 `Disconnected`、run 标记 `Interrupted`、问题标记
`Cancelled`，不自动重放 prompt。

## 模块入口与验证

调用方直接使用 `orchestration`、`stt`、`text_model`、`tts`、`input`、`playback` 和 `tasks`。
任务适配器使用 `tasks::infrastructure::{acp, sqlite}`。接口从职责所属模块导入，已删除旧路径兼容层。
本次没有新增具体文本模型供应商实现，也没有改变现有模型消息的表达能力。

测试覆盖：

- `furica-executor/tests/behavior/mod.rs`：fake executor 下的多轮复用、问题回答/超时、
  取消后继续、detach、幂等和跨会话隔离。
- `furica-executor/tests/behavior/acp.rs` + `tests/fixtures/scripted_agent.py`：真实 ACP
  协议的 session/new、两轮 prompt、permission、elicitation 和 close 冒烟。
- `tasks::application::manager`、`tasks::infrastructure::sqlite` 的单元测试覆盖重启恢复
  与旧表迁移。
- 既有能力调用、输入输出上限、授权顺序、打断、播放失效和 TTS 回归继续通过。
