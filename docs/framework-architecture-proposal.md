# Furica 可替换能力组件架构草案

> 历史设计记录。当前任务入口与模块边界以 [Orchestrator / Executor 任务边界](orchestrator-executor-task-refactor.md) 和根目录 Architecture 为准；文中旧语音运行时和显式 Session 输入接口已移除。

> 本文保留早期架构提案。2026-10-20 起，本地能力包更名为 `furica-local`：默认 VAD 独立于 Executor，启用 `sensevoice` 后通过 Executor 的 `Stt` 端口提供本地 ASR；当前边界与目录以 [DDD 组织说明](ddd-organization.md) 和 [本地能力 README](../furica-local/README.md) 为准。

日期：2026-10-16。状态：已创建根 workspace 与外层 `furica-adapters`，实现首批云端 STT/TTS；VAD 接入与契约调整另行讨论。

2026-10-17：业务编排与平级能力模块已整理，当前边界见 [Executor 编排说明](executor-orchestration.md)。

## 本轮已确认需求

- VAD、STT、TTS 及未来模型实现，作为 Furica 的可替换组件。
- 重点是更替具体模型实现，不要求所有实现都提供脱离 Furica 的通用 SDK。
- 启动时按配置选择；更改后重建会话或重启。首期不需要运行中热切换。
- 沿用语音适配规划：先整句 STT、完整文本输入的流式 TTS；先阿里云与火山，再腾讯；播放链路后续处理。
- 新的类型定义或既有类型调整，先向用户确认。

## 判断与依据

`furica-local` 独立于 Executor 是合理的依赖隔离。其普通依赖为 `ort` 与 `thiserror`，没有 Executor；之前的提案也明确要求独立实现，暂不接入业务模块。证据：[VAD manifest](../furica-local/Cargo.toml)、[已确认的原提案](silero-vad-interface-proposal.md)。

但它当前是 Silero 推理与触发算法库，还不是接入 Furica 能力契约的完整适配器。Executor 的 `Vad` 是同步、非阻塞的逐帧判断；`SileroVad` 是有连续状态的阻塞推理，并自带开始/结束检测。因此现有分包方向合理，接入边界仍不完整。证据：[Executor 输入契约](../furica-executor/src/input/ports.rs)、[Silero 实现](../furica-local/src/lib.rs)。

原先把 TTS/STT 具体实现默认放进 Executor 的计划，需要按本轮可替换组件目标调整：能力契约属于 Executor，供应商协议与推理实现位于外层适配器。

## 建议框架

| 部分 | 职责 | 依赖规则 |
| --- | --- | --- |
| `furica-executor` | 定义能力契约，编排授权、会话、轮次、工具调用、取消与播放交付 | 不新增对具体语音/模型供应商或 ONNX 引擎的依赖 |
| `furica-adapters`，建议新增 | 实现 VAD、STT、TTS、文本模型、全双工模型等能力；处理鉴权、服务消息、格式转换及工作线程 | 依赖 Executor 的公开契约；按启用功能依赖具体引擎与网络组件 |
| `furica-local`，保留 | 已有 Silero 推理与触发实现 | 继续作为 Silero 适配器使用的底层库；无需为对称性增加一套通用 SDK |
| 编排层应用 | 读取配置，创建选中的组件与资源，注入 Executor，管理启动与退出 | 依赖 Executor 与所选适配器；供应商选择发生在这里 |

以下箭头表示编译依赖，名称为建议：

```mermaid
flowchart LR
    Orchestrator[编排层应用] --> Executor[furica-executor]
    Orchestrator --> Adapters[furica-adapters]
    Adapters --> Executor
    Adapters --> Vad[furica-local / Silero 引擎]
```

Executor 持有编排层注入的能力实现，通过契约调用它们，不在 Executor 中读取供应商名称并自行创建实现。业务调用方向与编译依赖方向可以不同。

现有 `CascadedBackend::new` 已接收 `Arc<dyn Stt>`、`Arc<dyn TextModel>` 和 `Arc<dyn Tts>`；这是可沿用的组装方式，无需再加一层通用模型管理器。证据：[组合后端构造](../furica-executor/src/orchestration/application/cascade/mod.rs)。

## 能力对等的含义

VAD、声纹验证、STT、文本模型、TTS、全双工语音模型，在 Executor 外都有可替换的实现，并遵循相同的依赖隔离原则。各能力保留自己的输入输出语义和执行方式。

- VAD 维护连续音频状态，并可能使用本地阻塞推理。
- STT 首期处理完整语句，返回最终文本。
- 文本模型负责文本与工具调用结果，不应自行调用 TTS。
- TTS 从完整文本产生音频流，Executor 统一收集；适配器不再提供完整音频方法。
- 全双工模型使用已有 `VoiceBackend` 会话契约，由 `VoicePipeline` 选择对应分支，不强行拆成独立 STT 与 TTS。

这些区别在现有 [输入契约](../furica-executor/src/input/ports.rs)、[级联能力契约](../furica-executor/src/orchestration/application/cascade/mod.rs) 与 [会话端口](../furica-executor/src/orchestration/ports.rs) 中已经存在。建议保留这些能力边界，不引入所有实现共同继承的万能 `Model` 或 JSON 输入输出接口。

## 模型替换与模块组织

建议先采用一个外层适配器 crate，通过模块与可选功能隔离实现：

```text
furica-executor/
  能力契约与现有编排

furica-adapters/
  silero/        VAD 集成、顺序工作线程、格式与时间轴转换
  aliyun/        STT、TTS；未来按需加入文本模型
  volcengine/    STT、TTS；未来按需加入其他能力
  tencent/       后续实现
  共用工具       仅提取已证实重复的传输、PCM 和流收集逻辑

furica-local/
  已有 Silero 推理与触发实现
```

能力契约由 Executor 按职责组织；适配器内部可按供应商组织，以共用鉴权和连接配置。同一供应商不意味着所有能力必须同时选用，例如 STT 可选阿里、TTS 可选火山。

同一协议下更换模型版本，优先通过该适配器的配置完成。只有输入输出能力、服务消息或推理引擎发生实质变化时，才增加新的适配实现；不按每个模型版本新增 crate。配置必须在启动时验证所选模型与接口能力是否匹配。

单独发布、原生依赖隔离或维护边界出现实际需求时，再拆分供应商 crate。当前不为每个能力、每个供应商和每个模型分别建包，也暂不抽取 `furica-contracts`。Executor 中已有契约可先复用。

## VAD 接入需要先解决的三个问题

### 执行方式

Executor 要求 `Vad::detect` 在 ingress actor 上非阻塞执行；Silero 的 `process` 明确阻塞调用线程。直接使用互斥锁包住推理，仍会阻塞 actor。适配器需要为连续音频提供有界、按序的工作执行方式；不能用上一帧结果冒充当前帧判断。证据：[Executor `Vad`](../furica-executor/src/input/ports.rs)、[Silero `process`](../furica-local/src/lib.rs)。

### 语音边界的唯一归属

Executor 当前根据逐帧 Speech/Silence 累计静音并产生结束事件；Silero 自己也有阈值、开始确认、结束确认和可回溯边界。两者串联可能重复确认边界，并损失采样点语义。证据：[Executor 边界判断](../furica-executor/src/orchestration/application/runtime/input.rs)、[Silero 输出与事件](../furica-local/src/lib.rs)。

建议由输入处理侧统一生成有序的语音边界，Executor 校验并消费边界，继续拥有会话授权和业务策略。复用 Silero 触发器时，Executor 不再为相同语句重复累计结束静音。正式端口及事件定义须先确认；不能直接把现有 Silero 事件塞入旧 `VadActivity`。

### 音频格式与时间轴

Silero 固定 16 kHz、512 样本，Executor 默认 24 kHz 且接受不同长度音频帧。适配层负责为 VAD 重采样、分帧，并把边界关联回 Executor 持有的音频顺序；不能把 16 kHz 采样位置直接当成 24 kHz 位置。证据：[VAD 常量](../furica-local/src/lib.rs)、[Executor 默认格式](../furica-executor/src/config.rs)、[音频帧校验](../furica-executor/src/audio.rs)。

工作状态属于对应连续音频流。重建会话时要明确是否重建该输入流、何时 reset，以及如何排空或丢弃旧工作结果；不隐含为进程级共享状态。

无论如何调整输入执行方式，均保留 VAD、声纹授权先于云端对话链路的顺序；适配器不自行决定何时建立远端会话或发送未授权音频。证据：[授权入口](../furica-executor/src/orchestration/application/runtime/startup.rs)、[输入授权处理](../furica-executor/src/orchestration/application/runtime/input.rs)。

## 建议推进顺序

1. 确认本文职责与依赖方向，保持首期启动时选择与构造注入。
2. 先确认 VAD 的阻塞执行、边界归属、时间轴和必要的端口调整，再定义相关类型。
3. 实施语音适配器时放入外层，先阿里云，再火山；复用现有 STT/TTS 契约和测试替身。
4. 根据实际替换需求调整现有契约的模块位置，保留必要的重导出，避免只为目录整齐大规模迁移。
5. 将来添加其他文本模型或全双工实现时，各自实现对应能力端口，不增加通用模型协议。

验收重点是：换实现不修改 Executor 业务流程；未启用的原生模型不进入普通构建；不同连续音频流不共享 VAD 状态；取消和重建后不交付旧轮结果；语音适配器保持已有授权顺序与音频上限。

## 现状限制与后续整理

Executor 当前并非已完全隔离具体实现：`tasks/infrastructure` 包含 ACP、SQLite，manifest 直接依赖二者，错误类型也包含存储错误。证据：[任务适配器](../furica-executor/src/tasks/infrastructure/mod.rs)、[依赖](../furica-executor/Cargo.toml)、[错误](../furica-executor/src/error.rs)。这是现状，不应把目标依赖图描述成已经完成；是否迁出这些已有实现另行决定，不阻塞新增语音适配器采用外层实现。

已将 workspace 清单移至仓库根目录，成员为同级 `furica-executor`、`furica-local`、`furica-adapters`，移除了 Executor 清单中的旧成员路径。Executor 原有任务实现仍保留，VAD 代码与契约未改。当前可执行验证方式见 [适配器说明](../furica-adapters/README.md)。
