# DDD 模块组织

Executor 执行任务并维护主对话记录。Orchestrator 按自动话题标签从全局消息序列组装上下文。ACP 运行使用独立的运行 ID，每次执行一个提示。

```text
furica-executor/src/
  tasks/
    domain.rs              任务状态与快照
    ports.rs               Generate / Transcribe / Synthesize / Acp 与回调
    application/           并发调度、完整请求循环、控制与保存确认
  conversation/
    domain/                Message、Run、ToolCall 和 Question
    application/           记录状态、ACP 生命周期与保存确认
    ports.rs               Executor、ExecutionInput、ExecutionEvent
  stt/、text_model/、tts/   供应商无关的能力契约和调用校验
furica-orchestrator/src/
  facade/application/         嵌入式接口和查询投影
  router/domain.rs            事件、任务用途、分发决定和公开结果
  router/application/         事件处理、任务调度、工具声明与分发、问答与音频输入
  configuration/application/  编排配置；items/ 保存配置项规则、局部补丁、只读地址与非密钥绑定
  infrastructure/config_items.rs  一次有界读取 config-items.toml；与旧默认字节相同的文件按随包定义解释，不改写自定义文件
  workspace.rs                工作区相对路径读取；不跟随符号链接，限制遍历和分页
  prompts/ports.rs            PromptStrategy 提示词构造接口
  prompts/application.rs      TemplateStrategy、模板选择、变量替换与字节限制
  infrastructure/prompts.rs   系统与 Router 提示词 TOML 读取
  infrastructure/components/  按配置装配所用模型和 ACP 能力
  infrastructure/audio/       有界 PCM 分段
  infrastructure/sqlite/      配置、完整业务记录、任务及其接收凭据
  voice/domain.rs             语音转写清理与无效文字剪枝，不改写键盘输入或供应商原始转写
```

Router 在任务执行时组装上下文。Executor 通过回调提交工具请求，收到记录确认后继续执行。[ACP 任务](../furica-executor/src/tasks/application/acp.rs) 在运行记录提交后调用 Agent。

本地能力位于 `furica-local`（原 `furica-vad`）：`vad/domain/` 保存边界触发规则，
`vad/infrastructure/` 保存 Silero ONNX 推理；`asr/infrastructure/` 保存 SenseVoiceSmall
本地 STT 适配器及其特征提取、解码机制。启用 `sensevoice` feature 时依赖 Executor 的
`Stt`、`Utterance` 和错误类型，Executor 不反向依赖本地实现。ASR 不新增领域模型，
不接管会话、VAD 分段或云端供应商实现。麦克风组合流程仅在示例中组织。

公开 API 与迁移说明见 [主对话数据流](session-data-flow.md) 和
[Executor README](../furica-executor/README.md)。

## furica-adapters 的边界与组织

适配器 crate 位于 Executor 外层，承担 DDD 中的基础设施适配与协议转换职责。业务规则、公共消息、能力端口及调用校验仍由 Executor 拥有；供应商配置、鉴权、请求编码、HTTP/WebSocket 与 SSE 状态属于外层实现。

语音适配器保留 `furica_adapters::{aliyun, volcengine}` 入口；文本协议统一归入 `furica_adapters::text_model::{openai_compatible, openai_responses, anthropic}`。按本次确认只保留新的文本公共路径，不保留根目录旧路径重导出。各协议的 `mod.rs` 继续导出原有配置和适配器类型，模型配置调整后，构造参数中的 `provider_id` 由 Orchestrator 供应商记录提供，替代单独的 `isolation_scope`；trait 实现与 feature 开关保持不变。内部 `config` 和 `infrastructure` 模块不成为新的公共导入路径。

```text
furica-adapters/src/
  lib.rs                           公开供应商/协议模块及 feature 边界
  aliyun/、volcengine/
    mod.rs                         原有 STT/TTS 适配器与配置的公开入口
    config.rs                      既有供应商配置，包含模型、凭证、端点和音频设置
    infrastructure/
      mod.rs                       汇总 STT/TTS 实现
      stt.rs                       Executor Stt 端口实现、识别请求与结果转换
      tts.rs                       Executor Tts 端口实现、供应商流与 PCM 转换
  text_model/                      文本模型能力的适配器分组
    mod.rs                         按 feature 导出三个协议模块
    openai_compatible/、openai_responses/、anthropic/
      mod.rs                         原有 Config 与 TextModel 实现的公开入口
      config.rs                      服务、模型绑定、供应商身份和协议能力配置
      infrastructure/
        mod.rs                       构造适配器、实现 Executor TextModel 端口并打开调用
        request.rs                   Executor 请求到供应商 JSON 的转换
        stream.rs                    单次调用的协议状态、缓冲和 Executor 事件转换
        continuation.rs              Responses/Anthropic 原始续接材料的投影与检查
  infrastructure/                  crate 内私有的共用机制
    mod.rs                         按 feature 组织共用实现
    http.rs                        HTTP 客户端、TLS/端点检查、鉴权头、取消和状态错误
    speech.rs                      WAV/Base64、PCM 半样本、语音 JSON 响应与增量读取
    text/
      mod.rs                       共用文本机制的内部入口
      codec.rs                     请求资源边界、来源标识及协议值转换
      transport.rs                 文本 HTTP 请求与有界 SSE 读取
  tests/
    mod.rs                         按 feature 选择现有测试
    http.rs                        回环 HTTP 测试夹具
    speech.rs                      既有语音协议与音频回归
    text.rs                        既有文本协议、续接、取消和资源回归
```

`config.rs` 保存部署与供应商配置，不将其包装为业务领域对象。`State`、`Tool`、`Item`、`Part`、`Block` 等既有中间状态留在相应 `stream.rs`，不提升为公共模型。`request.rs` 和 `continuation.rs` 只承担已有的协议转换与校验，不执行工具、不维护会话历史、不调度 TTS。

共用基础设施不依赖具体供应商模块；具体适配器依赖共用机制和 Executor 的公开契约。Executor 不反向依赖 adapters。没有为目录对称而增加 `domain.rs`、`application.rs`、新端口、实体、仓储、注册中心或通用基类。

此前根目录的 `aliyun.rs`、`volcengine.rs` 和三个文本协议单文件已拆入对应模块；三个文本协议目录进一步收拢到 `text_model/`；`cloud.rs`、`http.rs`、`text.rs` 的机制移入私有 `infrastructure`；原测试迁入 `tests/`。没有保留旧私有模块别名，也没有复制协议实现。

验证沿用现有 19 项适配器测试和 2 项文档示例，并检查五个供应商/协议 feature 独立启用、默认无 feature 构建、Clippy 和 Rust 1.88 编译。文件移动不新增重复行为测试。


## Orchestrator 配置实例与热更新

`furica-orchestrator/src/infrastructure/components` 统一负责基于配置的文本模型、STT/TTS 与 ACP 构建，
Components 将对应 OrchestratorConfig、渲染提示词、实例和取消令牌组成一组资源，ComponentManager 串行管理替换。
OrchestratorConfig 保持纯数据定义，配置数据库仍归 infrastructure/sqlite。

facade/application/configuration 编排保存和显式重载：仅保存文本模型配置时共享语音、ACP 和生命周期资源，
构建所选模型并事务保存、发布，现有任务不受影响。其他配置变更与显式 reload 先构建候选资源，
再关闭业务接入、中断旧任务并落库，最后发布新资源。基础设施组件不反向调用 Orchestrator。
Components 直接持有模型与能力，不再装配旧 VoiceBackend；Executor 的统一任务端口承担执行。详细边界见 [实例管理与热更新方案](configured-components-proposal.md)。

文本供应商目录、模型引用及默认/用途选择规则集中在 Orchestrator 的
`configuration/application/models.rs`；`infrastructure/components` 只装配所选模型和管理资源。
Executor 任务仍接收固定的 `Arc<dyn TextModel>`，不认识供应商目录或 Orchestrator 用途。
本地 ONNX 加载属于 `furica-local/src/onnx` 基础设施；VAD/ASR 保留各自的张量契约与解码，
不向 Executor 增加 ONNX 依赖。

内置 VAD 的四项调节参数位于 Orchestrator 的 `configuration/application/voice.rs::VadSettings`，
通过既有 `VadConfig` 交给分段基础设施；不新增 STT、Utterance 或任务类型。
按住暂停收音属于 Shell 物理输入控制：丢弃新采集音频、保持心跳和既有 Orchestrator 语音段；
Orchestrator 没有收到新音频时不推进 VAD 样本计时，不添加空帧或新的输入消息类型。
